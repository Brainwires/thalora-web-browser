//! Native WebRTC support for Thalora built on [`rtci`] 1.1 and [`rtci_host`] 0.8.
//!
//! This crate exposes a clean, W3C-aligned, single-threaded (`Rc`, `!Send`)
//! host layer — [`ThaloraWebRtcSession`] and [`ThaloraPeerConnection`] — backed
//! by [`rtci_host::Peer`] with [`BehaviourProfile::Chrome`] (enabling DTLS 1.3
//! and `X25519MLKEM768` post-quantum hybrid key exchange by default) and
//! Thalora's SSRF-enforcing [`ThaloraNetGate`].
//!
//! # Threading
//!
//! Like `rtci_host::Peer` and V8's `PageRuntime`, [`ThaloraWebRtcSession`] and
//! [`ThaloraPeerConnection`] are single-threaded (`!Send`) and must be driven
//! inside a [`tokio::task::LocalSet`].

pub mod gate;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;

pub use gate::{
    ThaloraNetGate, ThaloraWebRtcPolicy, is_loopback_ip, is_restricted_port,
    loopback_override_enabled,
};
use rtci::data_channel::RTCDataChannelInit;
use rtci::peer_connection::certificate::RTCCertificate;
use rtci::peer_connection::configuration::{RTCBundlePolicy, RTCConfiguration};
pub use rtci_host::{
    BehaviourProfile, CertificateInfo, CertificateStore, CreatedChannel, Direction, ErrorKind,
    FingerprintInfo, Host, IceServerArg, IceServerSpec, JsEvent, KeygenArg, MdnsMode, NetGate,
    NetIo, PairCandidate, Payload, Peer, PeerConfiguration, PeerDescriptions, PeerOptions,
    PlainNetIo, Proto, Reach, ReachKind, SelectedPair, ServerTransport, Verdict,
    certificate_fingerprints, certificate_from_pem, certificate_to_pem, check_ice_servers,
    generate_certificate, media_types, parse_ice_servers,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

/// Result type for Thalora WebRTC operations.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors produced by [`ThaloraWebRtcSession`] and [`ThaloraPeerConnection`].
#[derive(Debug, Clone, Error)]
pub enum Error {
    /// Error from `rtci-host` / `rtci`, preserving its W3C [`ErrorKind`] so
    /// JavaScript bindings can map directly to `TypeError` / `DOMException`.
    #[error("{0}")]
    Host(#[from] rtci_host::Error),

    /// Referenced peer handle does not exist in the session.
    #[error("Unknown RTCPeerConnection handle {0}")]
    PeerNotFound(u32),

    /// Invalid SDP type string (expected `"offer"`, `"pranswer"`, `"answer"`, or `"rollback"`).
    #[error("Invalid RTCSdpType '{0}'")]
    InvalidSdpType(String),
}

impl Error {
    /// The W3C / Web IDL exception kind corresponding to this error.
    pub fn kind(&self) -> ErrorKind {
        match self {
            Error::Host(e) => e.kind(),
            Error::PeerNotFound(_) => ErrorKind::InvalidState,
            Error::InvalidSdpType(_) => ErrorKind::Type,
        }
    }
}

/// W3C `RTCSdpType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SdpType {
    Offer,
    Pranswer,
    Answer,
    Rollback,
}

impl SdpType {
    /// Lowercase W3C string representation (`"offer"`, `"pranswer"`, `"answer"`, `"rollback"`).
    pub fn as_str(self) -> &'static str {
        match self {
            SdpType::Offer => "offer",
            SdpType::Pranswer => "pranswer",
            SdpType::Answer => "answer",
            SdpType::Rollback => "rollback",
        }
    }

    /// Parse a W3C `RTCSdpType` string.
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "offer" => Ok(SdpType::Offer),
            "pranswer" => Ok(SdpType::Pranswer),
            "answer" => Ok(SdpType::Answer),
            "rollback" => Ok(SdpType::Rollback),
            other => Err(Error::InvalidSdpType(other.to_string())),
        }
    }
}

/// W3C `RTCSessionDescriptionInit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDescription {
    #[serde(rename = "type")]
    pub sdp_type: SdpType,
    pub sdp: String,
}

impl SessionDescription {
    pub fn offer(sdp: impl Into<String>) -> Self {
        Self {
            sdp_type: SdpType::Offer,
            sdp: sdp.into(),
        }
    }

    pub fn answer(sdp: impl Into<String>) -> Self {
        Self {
            sdp_type: SdpType::Answer,
            sdp: sdp.into(),
        }
    }

    pub fn pranswer(sdp: impl Into<String>) -> Self {
        Self {
            sdp_type: SdpType::Pranswer,
            sdp: sdp.into(),
        }
    }

    pub fn rollback() -> Self {
        Self {
            sdp_type: SdpType::Rollback,
            sdp: String::new(),
        }
    }

    fn from_pair((kind, sdp): (String, String)) -> Option<Self> {
        let sdp_type = SdpType::parse(&kind).ok()?;
        Some(Self { sdp_type, sdp })
    }
}

/// W3C `RTCIceCandidateInit`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidateInit {
    pub candidate: String,
    #[serde(default)]
    pub sdp_mid: Option<String>,
    #[serde(default, rename = "sdpMLineIndex")]
    pub sdp_m_line_index: Option<u16>,
    #[serde(default)]
    pub username_fragment: Option<String>,
}

/// W3C `RTCIceServer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub credential: Option<String>,
}

impl IceServer {
    /// Convenience constructor for a STUN/TURN server without credentials.
    pub fn stun(url: impl Into<String>) -> Self {
        Self {
            urls: vec![url.into()],
            username: None,
            credential: None,
        }
    }

    /// Convenience constructor for a TURN server with long-term credentials.
    pub fn turn(
        url: impl Into<String>,
        username: impl Into<String>,
        credential: impl Into<String>,
    ) -> Self {
        Self {
            urls: vec![url.into()],
            username: Some(username.into()),
            credential: Some(credential.into()),
        }
    }

    fn to_arg(&self) -> IceServerArg {
        IceServerArg {
            urls: self.urls.clone(),
            username: self.username.clone(),
            credential: self.credential.clone(),
        }
    }
}

/// W3C `RTCIceTransportPolicy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IceTransportPolicy {
    #[default]
    All,
    Relay,
}

/// W3C `RTCBundlePolicy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BundlePolicy {
    #[default]
    #[serde(rename = "balanced")]
    Balanced,
    #[serde(rename = "max-compat")]
    MaxCompat,
    #[serde(rename = "max-bundle")]
    MaxBundle,
}

impl BundlePolicy {
    fn to_rtc(self) -> RTCBundlePolicy {
        match self {
            BundlePolicy::Balanced => RTCBundlePolicy::Balanced,
            BundlePolicy::MaxCompat => RTCBundlePolicy::MaxCompat,
            BundlePolicy::MaxBundle => RTCBundlePolicy::MaxBundle,
        }
    }
}

/// High-level `RTCConfiguration` for [`ThaloraPeerConnection`].
///
/// Defaults to [`BehaviourProfile::Chrome`] (DTLS 1.3 + `X25519MLKEM768`
/// post-quantum hybrid key exchange, browser-compatible SDP/BUNDLE/SCTP) and
/// [`MdnsMode::Off`] unless explicitly overridden.
#[derive(Clone, Debug)]
pub struct PeerConfig {
    pub ice_servers: Vec<IceServer>,
    pub ice_transport_policy: IceTransportPolicy,
    pub bundle_policy: BundlePolicy,
    pub ice_candidate_pool_size: u8,
    pub behaviour_profile: BehaviourProfile,
    pub mdns_mode: Option<MdnsMode>,
    pub certificates: Vec<RTCCertificate>,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            ice_servers: Vec::new(),
            ice_transport_policy: IceTransportPolicy::All,
            bundle_policy: BundlePolicy::Balanced,
            ice_candidate_pool_size: 0,
            behaviour_profile: BehaviourProfile::Chrome,
            mdns_mode: None,
            certificates: Vec::new(),
        }
    }
}

impl PeerConfig {
    fn parse_and_check_servers(&self, gate: &dyn NetGate) -> Result<Vec<IceServerSpec>> {
        let args: Vec<IceServerArg> = self.ice_servers.iter().map(IceServer::to_arg).collect();
        let specs = parse_ice_servers(&args)?;
        check_ice_servers(gate, &specs)?;
        Ok(specs)
    }
}

/// Options for [`ThaloraPeerConnection::create_data_channel`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataChannelConfig {
    #[serde(default = "default_ordered")]
    pub ordered: bool,
    #[serde(default)]
    pub max_packet_life_time: Option<u16>,
    #[serde(default)]
    pub max_retransmits: Option<u16>,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub negotiated: bool,
    #[serde(default)]
    pub id: Option<u16>,
    #[serde(default = "default_priority")]
    pub priority: u16,
}

fn default_ordered() -> bool {
    true
}

fn default_priority() -> u16 {
    256
}

impl Default for DataChannelConfig {
    fn default() -> Self {
        Self {
            ordered: true,
            max_packet_life_time: None,
            max_retransmits: None,
            protocol: String::new(),
            negotiated: false,
            id: None,
            priority: default_priority(),
        }
    }
}

impl DataChannelConfig {
    /// Reliable, ordered data channel (W3C default).
    pub fn reliable() -> Self {
        Self::default()
    }

    /// Unordered data channel with optional `max_retransmits`.
    pub fn unordered(max_retransmits: Option<u16>) -> Self {
        Self {
            ordered: false,
            max_retransmits,
            ..Self::default()
        }
    }

    fn to_rtc_init(&self) -> Result<RTCDataChannelInit> {
        let negotiated_id = if self.negotiated {
            Some(self.id.ok_or_else(|| {
                rtci_host::Error::new(
                    ErrorKind::Type,
                    "A negotiated RTCDataChannel requires an id",
                )
            })?)
        } else {
            None
        };

        let mut init = RTCDataChannelInit::new()
            .with_ordered(self.ordered)
            .with_protocol(self.protocol.clone())
            .with_priority(self.priority);
        if let Some(ms) = self.max_packet_life_time {
            init = init.with_max_packet_life_time(ms);
        }
        if let Some(count) = self.max_retransmits {
            init = init.with_max_retransmits(count);
        }
        if let Some(id) = negotiated_id {
            init = init.with_negotiated(id);
        }
        Ok(init)
    }
}

/// High-level `RTCPeerConnection` facade over [`rtci_host::Peer`].
///
/// Cheap to clone (`Rc`-backed) so V8 wrappers and async event pumps can hold
/// handles to the same peer connection on the isolate thread.
#[derive(Clone)]
pub struct ThaloraPeerConnection {
    peer: Rc<Peer>,
    gate: Rc<dyn NetGate>,
}

impl ThaloraPeerConnection {
    /// Create a peer connection using [`ThaloraNetGate`] and the OS socket
    /// factory ([`PlainNetIo`]).
    pub fn new(config: PeerConfig, policy: ThaloraWebRtcPolicy) -> Result<Self> {
        let mdns_mode = config.mdns_mode.or(Some(if policy.allow_mdns {
            MdnsMode::Resolve
        } else {
            MdnsMode::Off
        }));
        let config = PeerConfig {
            mdns_mode,
            ..config
        };
        let gate: Rc<dyn NetGate> = Rc::new(ThaloraNetGate::new(policy));
        let io: Rc<dyn NetIo> = Rc::new(PlainNetIo);
        Self::with_gate(config, gate, io)
    }

    /// Create a peer connection with an explicit [`NetGate`] and [`NetIo`].
    pub fn with_gate(config: PeerConfig, gate: Rc<dyn NetGate>, io: Rc<dyn NetIo>) -> Result<Self> {
        let ice_servers = config.parse_and_check_servers(&*gate)?;
        let options = PeerOptions {
            ice_servers,
            relay_only: config.ice_transport_policy == IceTransportPolicy::Relay,
            tls: None,
            certificates: config.certificates,
            bundle_policy: config.bundle_policy.to_rtc(),
            network: None,
            behaviour_profile: Some(config.behaviour_profile),
            mdns_mode: config.mdns_mode,
            ice_candidate_pool_size: config.ice_candidate_pool_size,
            media_stack: None,
        };
        let peer = Peer::new(options, Rc::clone(&gate), io)?;
        debug!("Created ThaloraPeerConnection");
        Ok(Self { peer, gate })
    }

    /// Underlying [`rtci_host::Peer`] handle for advanced embedder hooks.
    pub fn raw_peer(&self) -> &Rc<Peer> {
        &self.peer
    }

    /// Whether [`Self::close`] has been called or the peer has been torn down.
    pub fn is_closed(&self) -> bool {
        self.peer.is_closed()
    }

    /// Wait for the next batch of W3C events (`JsEvent`), or `None` once the
    /// connection is closed and all queued events have been drained.
    pub async fn next_events(&self) -> Option<Vec<JsEvent>> {
        self.peer.next_events().await
    }

    /// W3C `createOffer()`.
    pub fn create_offer(&self, ice_restart: bool) -> Result<SessionDescription> {
        let sdp = self.peer.create_offer(ice_restart)?;
        Ok(SessionDescription::offer(sdp))
    }

    /// W3C `createAnswer()`.
    pub fn create_answer(&self) -> Result<SessionDescription> {
        let sdp = self.peer.create_answer()?;
        Ok(SessionDescription::answer(sdp))
    }

    /// W3C `setLocalDescription()`.
    pub fn set_local_description(&self, description: &SessionDescription) -> Result<()> {
        self.peer
            .set_local_description(description.sdp_type.as_str(), description.sdp.clone())?;
        Ok(())
    }

    /// W3C `setRemoteDescription()`.
    ///
    /// Returns the operation id whose completion is reported via
    /// [`JsEvent::OpDone`].
    pub fn set_remote_description(&self, description: &SessionDescription) -> Result<u32> {
        Ok(self
            .peer
            .set_remote_description(description.sdp_type.as_str(), description.sdp.clone())?)
    }

    /// W3C `addIceCandidate()`.
    ///
    /// Returns the operation id whose completion is reported via
    /// [`JsEvent::OpDone`].
    pub fn add_ice_candidate(&self, init: &IceCandidateInit) -> Result<u32> {
        Ok(self.peer.add_ice_candidate(
            init.candidate.clone(),
            init.sdp_mid.clone(),
            init.sdp_m_line_index,
            init.username_fragment.clone(),
        )?)
    }

    /// W3C `localDescription`.
    pub fn local_description(&self) -> Option<SessionDescription> {
        self.peer
            .local_description()
            .and_then(SessionDescription::from_pair)
    }

    /// W3C `remoteDescription`.
    pub fn remote_description(&self) -> Option<SessionDescription> {
        self.peer
            .remote_description()
            .and_then(SessionDescription::from_pair)
    }

    /// All four W3C description slots (`current`/`pending` × `local`/`remote`).
    pub fn descriptions(&self) -> PeerDescriptions {
        self.peer.descriptions()
    }

    /// W3C `getConfiguration()`.
    pub fn configuration(&self) -> RTCConfiguration {
        self.peer.configuration()
    }

    /// W3C `setConfiguration()`: validates ICE server URLs against the active
    /// [`NetGate`], enforces W3C immutability rules (`bundlePolicy`,
    /// `certificates`, `iceCandidatePoolSize`), and updates ICE configuration.
    pub fn set_configuration(&self, config: PeerConfig) -> Result<()> {
        let ice_servers = config.parse_and_check_servers(&*self.gate)?;
        let certificates = if config.certificates.is_empty() {
            None
        } else {
            Some(config.certificates)
        };
        let update = PeerConfiguration {
            ice_servers,
            relay_only: config.ice_transport_policy == IceTransportPolicy::Relay,
            bundle_policy: config.bundle_policy.to_rtc(),
            certificates,
            ice_candidate_pool_size: config.ice_candidate_pool_size,
            tls: None,
        };
        self.peer.set_configuration(update)?;
        Ok(())
    }

    /// W3C `createDataChannel()`.
    pub fn create_data_channel(
        &self,
        label: &str,
        config: DataChannelConfig,
    ) -> Result<CreatedChannel> {
        let init = config.to_rtc_init()?;
        let (channel, id) = self.peer.create_data_channel(label, init)?;
        Ok(CreatedChannel { channel, id })
    }

    /// Send a UTF-8 text message on data channel `channel`, returning the
    /// updated `bufferedAmount`.
    pub fn send_text(&self, channel: u32, text: &str) -> Result<u32> {
        Ok(self.peer.send(channel, true, text.as_bytes())?)
    }

    /// Send a binary message on data channel `channel`, returning the updated
    /// `bufferedAmount`.
    pub fn send_binary(&self, channel: u32, data: &[u8]) -> Result<u32> {
        Ok(self.peer.send(channel, false, data)?)
    }

    /// SCTP stream id assigned to `channel`, once negotiated.
    pub fn data_channel_id(&self, channel: u32) -> Option<u16> {
        self.peer.data_channel_id(channel)
    }

    /// Set `bufferedAmountLowThreshold` for `channel`.
    pub fn set_buffered_amount_low_threshold(&self, channel: u32, threshold: u32) {
        self.peer
            .set_buffered_amount_low_threshold(channel, threshold);
    }

    /// Close data channel `channel`.
    pub fn close_data_channel(&self, channel: u32) {
        self.peer.close_data_channel(channel);
    }

    /// Negotiated `RTCSctpTransport.maxMessageSize`, once SCTP is up.
    pub fn max_message_size(&self) -> Option<u32> {
        self.peer.max_message_size()
    }

    /// W3C `addTransceiver()`.
    pub fn add_transceiver(&self, arg: media_types::TransceiverArg) -> Result<u32> {
        Ok(self.peer.add_transceiver(arg)?)
    }

    /// W3C `getTransceivers()`.
    pub fn transceivers(&self) -> Result<Vec<media_types::TransceiverInfo>> {
        Ok(self.peer.transceivers()?)
    }

    /// Attach or replace a sender track on `transceiver`.
    pub fn attach_track(
        &self,
        transceiver: u32,
        track: media_types::TrackArg,
        streams: Vec<String>,
    ) -> Result<()> {
        Ok(self.peer.attach_track(transceiver, track, streams)?)
    }

    /// Set transceiver direction (`"sendrecv"`, `"sendonly"`, `"recvonly"`, `"inactive"`).
    pub fn set_transceiver_direction(&self, transceiver: u32, direction: &str) -> Result<()> {
        Ok(self
            .peer
            .set_transceiver_direction(transceiver, direction)?)
    }

    /// Stop `transceiver`.
    pub fn stop_transceiver(&self, transceiver: u32) -> Result<()> {
        Ok(self.peer.stop_transceiver(transceiver)?)
    }

    /// Set codec preferences on `transceiver`.
    pub fn set_codec_preferences(
        &self,
        transceiver: u32,
        codecs: Vec<media_types::CodecArg>,
    ) -> Result<()> {
        Ok(self.peer.set_codec_preferences(transceiver, codecs)?)
    }

    /// Set RTP header extensions to negotiate on `transceiver`.
    pub fn set_header_extensions_to_negotiate(
        &self,
        transceiver: u32,
        uris: Vec<String>,
    ) -> Result<()> {
        Ok(self
            .peer
            .set_header_extensions_to_negotiate(transceiver, uris)?)
    }

    /// W3C `RTCRtpSender.getParameters()`.
    pub fn sender_parameters(&self, transceiver: u32) -> Result<serde_json::Value> {
        Ok(self.peer.sender_parameters(transceiver)?)
    }

    /// W3C `RTCRtpReceiver.getParameters()`.
    pub fn receiver_parameters(&self, transceiver: u32) -> Result<serde_json::Value> {
        Ok(self.peer.receiver_parameters(transceiver)?)
    }

    /// Write a raw RTP packet (including header) for `transceiver`.
    pub fn write_rtp(&self, transceiver: u32, data: &[u8]) -> Result<bool> {
        Ok(self.peer.write_rtp(transceiver, data)?)
    }

    /// Write an encoded media frame for `transceiver`.
    pub fn write_frame(&self, transceiver: u32, data: &[u8], duration_ms: f64) -> Result<bool> {
        Ok(self.peer.write_frame(transceiver, data, duration_ms)?)
    }

    /// Reserve the RTP timestamp for an encoded transform frame.
    pub fn reserve_frame(
        &self,
        transceiver: u32,
        duration_ms: f64,
    ) -> Result<Option<media_types::SenderFrameInfo>> {
        Ok(self.peer.reserve_frame(transceiver, duration_ms)?)
    }

    /// Write an encoded transform frame at a previously reserved RTP timestamp.
    pub fn write_frame_at(
        &self,
        transceiver: u32,
        data: &[u8],
        duration_ms: f64,
        rtp_timestamp: u32,
    ) -> Result<bool> {
        Ok(self
            .peer
            .write_frame_at(transceiver, data, duration_ms, rtp_timestamp)?)
    }

    /// Enable/disable encoded frame delivery (`JsEvent::EncodedFrame`) for a receiver.
    pub fn set_receiver_transform(&self, transceiver: u32, on: bool) -> Result<()> {
        Ok(self.peer.set_receiver_transform(transceiver, on)?)
    }

    /// Enable/disable raw RTP delivery (`JsEvent::Rtp`) for a receiver.
    pub fn set_receiver_read_rtp(&self, transceiver: u32, on: bool) -> Result<()> {
        Ok(self.peer.set_receiver_read_rtp(transceiver, on)?)
    }

    /// Enable/disable assembled frame delivery (`JsEvent::MediaFrame`) for a receiver.
    pub fn set_receiver_read_frames(&self, transceiver: u32, on: bool) -> Result<()> {
        Ok(self.peer.set_receiver_read_frames(transceiver, on)?)
    }

    /// Request a keyframe (PLI) from the remote sender.
    pub fn request_key_frame(&self, transceiver: u32) -> Result<bool> {
        Ok(self.peer.request_key_frame(transceiver)?)
    }

    /// W3C `getStats()`; optional `selector` is `(transceiver_key, is_sender)`.
    pub fn get_stats(&self, selector: Option<(u32, bool)>) -> Result<Vec<serde_json::Value>> {
        Ok(self.peer.stats(selector)?)
    }

    /// Active ICE selected candidate pair as `(local, remote)` socket addresses.
    pub fn selected_pair(&self) -> Option<(SocketAddr, SocketAddr)> {
        self.peer.selected_pair()
    }

    /// Detailed ICE selected candidate pair metadata.
    pub fn ice_selected_pair(&self) -> Option<SelectedPair> {
        self.peer.ice_selected_pair()
    }

    /// Close the peer connection and stop its sockets and driver task. Idempotent.
    pub fn close(&self) {
        self.peer.close();
    }
}

/// Per-page / per-realm WebRTC host session for Thalora's `PageRuntime`.
///
/// Tracks all active [`ThaloraPeerConnection`] instances and generated
/// `RTCCertificate`s under a shared [`ThaloraWebRtcPolicy`] / [`ThaloraNetGate`],
/// closing every open connection automatically on [`Self::close_all`] or `Drop`.
pub struct ThaloraWebRtcSession {
    policy: ThaloraWebRtcPolicy,
    gate: Rc<dyn NetGate>,
    io: Rc<dyn NetIo>,
    peers: RefCell<HashMap<u32, ThaloraPeerConnection>>,
    certificates: RefCell<CertificateStore>,
    next_peer_id: Cell<u32>,
}

impl ThaloraWebRtcSession {
    /// Create a new session enforcing `policy` over OS sockets.
    pub fn new(policy: ThaloraWebRtcPolicy) -> Self {
        let gate: Rc<dyn NetGate> = Rc::new(ThaloraNetGate::new(policy.clone()));
        let io: Rc<dyn NetIo> = Rc::new(PlainNetIo);
        Self {
            policy,
            gate,
            io,
            peers: RefCell::new(HashMap::new()),
            certificates: RefCell::new(CertificateStore::default()),
            next_peer_id: Cell::new(1),
        }
    }

    /// Session with [`ThaloraWebRtcPolicy::strict`].
    pub fn strict() -> Self {
        Self::new(ThaloraWebRtcPolicy::strict())
    }

    /// Session with [`ThaloraWebRtcPolicy::from_env`].
    pub fn from_env() -> Self {
        Self::new(ThaloraWebRtcPolicy::from_env())
    }

    /// Session with [`ThaloraWebRtcPolicy::allow_loopback`].
    pub fn allow_loopback() -> Self {
        Self::new(ThaloraWebRtcPolicy::allow_loopback())
    }

    /// Active security policy for this session.
    pub fn policy(&self) -> &ThaloraWebRtcPolicy {
        &self.policy
    }

    /// Shared [`NetGate`] enforced for all peers in this session.
    pub fn gate(&self) -> &Rc<dyn NetGate> {
        &self.gate
    }

    /// Create and register a new [`ThaloraPeerConnection`], returning its
    /// session handle id and cloneable peer handle.
    pub fn create_peer(&self, mut config: PeerConfig) -> Result<(u32, ThaloraPeerConnection)> {
        if config.mdns_mode.is_none() {
            config.mdns_mode = Some(if self.policy.allow_mdns {
                MdnsMode::Resolve
            } else {
                MdnsMode::Off
            });
        }
        let peer =
            ThaloraPeerConnection::with_gate(config, Rc::clone(&self.gate), Rc::clone(&self.io))?;
        let id = self.next_peer_id.get();
        self.next_peer_id.set(id.wrapping_add(1).max(1));
        self.peers.borrow_mut().insert(id, peer.clone());
        Ok((id, peer))
    }

    /// Look up an active peer connection by handle id.
    pub fn get_peer(&self, id: u32) -> Option<ThaloraPeerConnection> {
        self.peers.borrow().get(&id).cloned()
    }

    /// Look up an active peer connection or return [`Error::PeerNotFound`].
    pub fn require_peer(&self, id: u32) -> Result<ThaloraPeerConnection> {
        self.get_peer(id).ok_or(Error::PeerNotFound(id))
    }

    /// Close and remove peer `id`. Returns `true` if a peer existed for `id`.
    pub fn close_peer(&self, id: u32) -> bool {
        if let Some(peer) = self.peers.borrow_mut().remove(&id) {
            peer.close();
            true
        } else {
            false
        }
    }

    /// Close and remove all peer connections owned by this session (e.g. on page
    /// navigation or tab teardown).
    pub fn close_all(&self) {
        let peers: Vec<ThaloraPeerConnection> =
            self.peers.borrow_mut().drain().map(|(_, p)| p).collect();
        for peer in peers {
            peer.close();
        }
    }

    /// Number of currently registered peer connections.
    pub fn active_peer_count(&self) -> usize {
        self.peers.borrow().len()
    }

    /// W3C `RTCPeerConnection.generateCertificate()`, storing the result in the
    /// session's [`CertificateStore`].
    pub fn generate_certificate(
        &self,
        algorithm: &KeygenArg,
        expires_at_ms: f64,
    ) -> Result<CertificateInfo> {
        let cert = generate_certificate(algorithm, expires_at_ms)?;
        let info = self.certificates.borrow_mut().insert(cert)?;
        Ok(info)
    }

    /// Resolve certificate ids previously returned by [`Self::generate_certificate`].
    pub fn resolve_certificates(&self, ids: &[u32]) -> Result<Vec<RTCCertificate>> {
        let store = self.certificates.borrow();
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            out.push(store.get(id)?);
        }
        Ok(out)
    }

    /// Remove a certificate from the session store when garbage collected.
    pub fn remove_certificate(&self, id: u32) {
        self.certificates.borrow_mut().remove(id);
    }
}

impl Default for ThaloraWebRtcSession {
    fn default() -> Self {
        Self::strict()
    }
}

impl Drop for ThaloraWebRtcSession {
    fn drop(&mut self) {
        self.close_all();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn run_local<F: std::future::Future<Output = ()>>(f: F) {
        tokio::task::LocalSet::new().run_until(f).await;
    }

    fn drain_ice_candidates(events: &[JsEvent], start: usize) -> Vec<IceCandidateInit> {
        events[start..]
            .iter()
            .filter_map(|e| match e {
                JsEvent::IceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_m_line_index,
                    username_fragment,
                    ..
                } => Some(IceCandidateInit {
                    candidate: candidate.clone(),
                    sdp_mid: sdp_mid.clone(),
                    sdp_m_line_index: *sdp_m_line_index,
                    username_fragment: username_fragment.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Pump events on both peers simultaneously, trickling ICE candidates in both
    /// directions until `done(events_a, events_b)` returns `true`.
    async fn pump_until(
        a: &ThaloraPeerConnection,
        b: &ThaloraPeerConnection,
        ea: &mut Vec<JsEvent>,
        eb: &mut Vec<JsEvent>,
        trickled_a: &mut usize,
        trickled_b: &mut usize,
        done: impl Fn(&[JsEvent], &[JsEvent]) -> bool,
    ) {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                for cand in drain_ice_candidates(ea, *trickled_a) {
                    b.add_ice_candidate(&cand).expect("trickle a -> b");
                }
                *trickled_a = ea.len();

                for cand in drain_ice_candidates(eb, *trickled_b) {
                    a.add_ice_candidate(&cand).expect("trickle b -> a");
                }
                *trickled_b = eb.len();

                if done(ea, eb) {
                    return;
                }

                tokio::select! {
                    batch = a.next_events() => {
                        if let Some(batch) = batch {
                            ea.extend(batch);
                        }
                    }
                    batch = b.next_events() => {
                        if let Some(batch) = batch {
                            eb.extend(batch);
                        }
                    }
                }
            }
        })
        .await
        .expect("timed out pumping peer events");
    }

    #[tokio::test]
    async fn strict_policy_blocks_ssrf_ice_servers_and_remote_candidates() {
        run_local(async {
            let session = ThaloraWebRtcSession::strict();

            // Cloud metadata & RFC 1918 & loopback STUN URLs must be rejected immediately.
            for bad_url in [
                "stun:169.254.169.254:3478",
                "stun:10.0.0.1:3478",
                "stun:127.0.0.1:3478",
                "stun:localhost:3478",
                "stun:198.51.100.10:22",
            ] {
                let err = session
                    .create_peer(PeerConfig {
                        ice_servers: vec![IceServer::stun(bad_url)],
                        ..Default::default()
                    })
                    .err()
                    .unwrap_or_else(|| panic!("strict policy must reject ICE server {bad_url}"));
                assert_eq!(err.kind(), ErrorKind::NotCapable);
            }

            // A peer created with no ICE servers must still reject a remote candidate
            // targeting AWS metadata (169.254.169.254) or RFC 1918 (10.0.0.1) via OpDone.
            let (_id, peer) = session.create_peer(PeerConfig::default()).unwrap();
            let op = peer
                .add_ice_candidate(&IceCandidateInit {
                    candidate: "candidate:1 1 udp 2122260223 169.254.169.254 50000 typ host"
                        .to_string(),
                    sdp_mid: Some("0".to_string()),
                    sdp_m_line_index: Some(0),
                    username_fragment: None,
                })
                .unwrap();

            let mut op_error = None;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < deadline {
                if let Some(events) = peer.next_events().await {
                    for event in events {
                        if let JsEvent::OpDone { op: done_op, error } = event
                            && done_op == op
                        {
                            op_error = error;
                            break;
                        }
                    }
                    if op_error.is_some() {
                        break;
                    }
                }
            }
            let err = op_error.expect("metadata remote candidate must fail with OpDone error");
            assert_eq!(err.kind(), ErrorKind::NotCapable);

            session.close_all();
            assert_eq!(session.active_peer_count(), 0);
            assert!(peer.is_closed());
        })
        .await;
    }

    #[tokio::test]
    async fn loopback_trickle_ice_dtls13_pq_datachannels_set_config_and_stats() {
        run_local(async {
            let session = ThaloraWebRtcSession::allow_loopback();
            let (id_a, a) = session.create_peer(PeerConfig::default()).unwrap();
            let (id_b, b) = session.create_peer(PeerConfig::default()).unwrap();
            assert_eq!(session.active_peer_count(), 2);

            // Create both an ordered/reliable channel and an unordered/unreliable channel
            // before generating the initial offer.
            let ordered_dc = a
                .create_data_channel("ordered-chat", DataChannelConfig::reliable())
                .unwrap();
            let unordered_dc = a
                .create_data_channel("unordered-telemetry", DataChannelConfig::unordered(Some(0)))
                .unwrap();

            // Offer/answer with trickle ICE (exchange SDP immediately without waiting for gathering).
            let offer = a.create_offer(false).unwrap();
            assert_eq!(offer.sdp_type, SdpType::Offer);
            a.set_local_description(&offer).unwrap();

            let op_remote_offer = b.set_remote_description(&offer).unwrap();
            let mut ea = Vec::new();
            let mut eb = Vec::new();
            let mut trickled_a = 0;
            let mut trickled_b = 0;

            pump_until(
                &a,
                &b,
                &mut ea,
                &mut eb,
                &mut trickled_a,
                &mut trickled_b,
                |_, eb| {
                    eb.iter().any(|e| {
                    matches!(e, JsEvent::OpDone { op, error: None } if *op == op_remote_offer)
                })
                },
            )
            .await;

            let answer = b.create_answer().unwrap();
            assert_eq!(answer.sdp_type, SdpType::Answer);
            b.set_local_description(&answer).unwrap();

            let op_remote_answer = a.set_remote_description(&answer).unwrap();

            // Wait for trickle ICE, DTLS 1.3 + X25519MLKEM768 handshake, SCTP, and both
            // DataChannels to open on both peers.
            pump_until(
                &a,
                &b,
                &mut ea,
                &mut eb,
                &mut trickled_a,
                &mut trickled_b,
                |ea, eb| {
                    let answer_applied = ea.iter().any(|e| {
                    matches!(e, JsEvent::OpDone { op, error: None } if *op == op_remote_answer)
                });
                    let a_connected = ea.iter().any(
                        |e| matches!(e, JsEvent::ConnectionState { state } if state == "connected"),
                    );
                    let b_connected = eb.iter().any(
                        |e| matches!(e, JsEvent::ConnectionState { state } if state == "connected"),
                    );
                    let a_opens = ea
                        .iter()
                        .filter(|e| matches!(e, JsEvent::DataChannelOpen { .. }))
                        .count();
                    let b_opens = eb
                        .iter()
                        .filter(|e| matches!(e, JsEvent::DataChannelOpen { .. }))
                        .count();
                    answer_applied && a_connected && b_connected && a_opens >= 2 && b_opens >= 2
                },
            )
            .await;

            // Locate remote channel handles on peer B by label.
            let b_ordered_handle = eb
                .iter()
                .find_map(|e| match e {
                    JsEvent::DataChannelOpen {
                        channel,
                        label,
                        ordered,
                        ..
                    } if label == "ordered-chat" => {
                        assert!(*ordered);
                        Some(*channel)
                    }
                    _ => None,
                })
                .expect("peer B received ordered-chat channel");
            let b_unordered_handle = eb
                .iter()
                .find_map(|e| match e {
                    JsEvent::DataChannelOpen {
                        channel,
                        label,
                        ordered,
                        max_retransmits,
                        ..
                    } if label == "unordered-telemetry" => {
                        assert!(!*ordered);
                        assert_eq!(*max_retransmits, Some(0));
                        Some(*channel)
                    }
                    _ => None,
                })
                .expect("peer B received unordered-telemetry channel");

            // Roundtrip text & binary on both ordered and unordered channels.
            a.send_text(ordered_dc.channel, "hello thalora ordered")
                .unwrap();
            a.send_binary(ordered_dc.channel, &[0xde, 0xad, 0xbe, 0xef])
                .unwrap();
            a.send_text(unordered_dc.channel, "ping unordered").unwrap();
            a.send_binary(unordered_dc.channel, &[1, 2, 3, 4, 5])
                .unwrap();
            b.send_text(b_ordered_handle, "ack ordered from b").unwrap();
            b.send_binary(b_unordered_handle, &[9, 8, 7]).unwrap();

            pump_until(
                &a,
                &b,
                &mut ea,
                &mut eb,
                &mut trickled_a,
                &mut trickled_b,
                |ea, eb| {
                    let a_msgs = ea
                        .iter()
                        .filter(|e| matches!(e, JsEvent::DataChannelMessage { .. }))
                        .count();
                    let b_msgs = eb
                        .iter()
                        .filter(|e| matches!(e, JsEvent::DataChannelMessage { .. }))
                        .count();
                    a_msgs >= 2 && b_msgs >= 4
                },
            )
            .await;

            let b_received: Vec<(u32, bool, Vec<u8>)> = eb
                .iter()
                .filter_map(|e| match e {
                    JsEvent::DataChannelMessage {
                        channel,
                        text,
                        data,
                    } => Some((*channel, *text, data.as_bytes().to_vec())),
                    _ => None,
                })
                .collect();
            assert!(b_received.contains(&(
                b_ordered_handle,
                true,
                b"hello thalora ordered".to_vec()
            )));
            assert!(b_received.contains(&(b_ordered_handle, false, vec![0xde, 0xad, 0xbe, 0xef])));
            assert!(b_received.contains(&(b_unordered_handle, true, b"ping unordered".to_vec())));
            assert!(b_received.contains(&(b_unordered_handle, false, vec![1, 2, 3, 4, 5])));

            let a_received: Vec<(u32, bool, Vec<u8>)> = ea
                .iter()
                .filter_map(|e| match e {
                    JsEvent::DataChannelMessage {
                        channel,
                        text,
                        data,
                    } => Some((*channel, *text, data.as_bytes().to_vec())),
                    _ => None,
                })
                .collect();
            assert!(a_received.contains(&(
                ordered_dc.channel,
                true,
                b"ack ordered from b".to_vec()
            )));
            assert!(a_received.contains(&(unordered_dc.channel, false, vec![9, 8, 7])));

            // Verify the active crypto provider supports X25519MLKEM768 hybrid PQ key
            // exchange and W3C getStats() reports DTLS 1.3 ("FEFC") + AEAD cipher
            // alongside data-channel and candidate-pair stats.
            let provider = rtci::crypto::default_provider().expect("crypto provider available");
            assert!(
                provider.crypto().verified_hybrid_key_exchange(
                    rtci::crypto::KeyExchangeAlgorithm::X25519MlKem768
                ),
                "expected aws-lc-rs provider to verify X25519MLKEM768 hybrid PQ key exchange"
            );

            let stats_a = a.get_stats(None).unwrap();
            let transport = stats_a
                .iter()
                .find(|s| s.get("type").and_then(|v| v.as_str()) == Some("transport"))
                .expect("getStats includes transport report");
            assert_eq!(
                transport.get("tlsVersion").and_then(|v| v.as_str()),
                Some("FEFC"),
                "expected DTLS 1.3 (FEFC) in transport stats: {transport}"
            );
            assert_eq!(
                transport.get("dtlsCipher").and_then(|v| v.as_str()),
                Some("TLS_AES_128_GCM_SHA256"),
                "expected DTLS 1.3 AEAD cipher in transport stats: {transport}"
            );
            assert_eq!(
                transport.get("dtlsState").and_then(|v| v.as_str()),
                Some("connected"),
                "expected connected DTLS transport: {transport}"
            );
            assert!(
                stats_a
                    .iter()
                    .any(|s| s.get("type").and_then(|v| v.as_str()) == Some("data-channel")),
                "getStats includes data-channel report"
            );
            assert!(
                stats_a
                    .iter()
                    .any(|s| s.get("type").and_then(|v| v.as_str()) == Some("candidate-pair")),
                "getStats includes candidate-pair report"
            );

            // Verify setConfiguration(): mutating ice_transport_policy succeeds, while
            // changing immutable bundle_policy returns InvalidModificationError.
            a.set_configuration(PeerConfig {
                ice_transport_policy: IceTransportPolicy::Relay,
                ..Default::default()
            })
            .expect("setConfiguration updating ice_transport_policy succeeds");
            let immutable_err = a
                .set_configuration(PeerConfig {
                    bundle_policy: BundlePolicy::MaxBundle,
                    ..Default::default()
                })
                .expect_err("changing bundlePolicy after construction must fail");
            assert_eq!(immutable_err.kind(), ErrorKind::InvalidModification);

            // Clean close via session.
            assert!(session.close_peer(id_a));
            assert!(session.close_peer(id_b));
            assert_eq!(session.active_peer_count(), 0);
            assert!(a.is_closed());
            assert!(b.is_closed());
            while a.next_events().await.is_some() {}
            while b.next_events().await.is_some() {}
        })
        .await;
    }

    #[tokio::test]
    async fn session_certificate_store_and_transceiver_offer() {
        run_local(async {
            let session = ThaloraWebRtcSession::allow_loopback();
            let expires_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as f64
                + 86_400_000.0;

            let cert_info = session
                .generate_certificate(
                    &KeygenArg {
                        name: "ECDSA".to_string(),
                        named_curve: Some("P-256".to_string()),
                        modulus_length: None,
                        public_exponent: None,
                        hash: None,
                    },
                    expires_ms,
                )
                .expect("ECDSA P-256 certificate generation succeeds");
            assert!(
                cert_info
                    .fingerprints
                    .iter()
                    .any(|f| f.algorithm == "sha-256")
            );

            let certs = session.resolve_certificates(&[cert_info.id]).unwrap();
            let (_id, peer) = session
                .create_peer(PeerConfig {
                    certificates: certs,
                    ..Default::default()
                })
                .unwrap();

            let transceiver = peer
                .add_transceiver(media_types::TransceiverArg {
                    kind: "audio".to_string(),
                    track: None,
                    direction: "sendrecv".to_string(),
                    streams: Vec::new(),
                    send_encodings: Vec::new(),
                    codec: None,
                    add_track: false,
                })
                .unwrap();
            let list = peer.transceivers().unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].key, transceiver);

            let offer = peer.create_offer(false).unwrap();
            assert!(offer.sdp.contains("m=audio"));
            assert!(offer.sdp.contains("a=fingerprint:sha-256"));

            session.remove_certificate(cert_info.id);
            assert!(session.resolve_certificates(&[cert_info.id]).is_err());
            session.close_all();
        })
        .await;
    }
}
