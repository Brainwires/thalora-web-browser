//! Networking, partitioned disk HTTP cache, encrypted persistent/ephemeral profiles,
//! safe download manager, and AX request/response interception & capture for Thalora.

pub mod cache;
pub mod downloads;
pub mod intercept;
pub mod profile;

pub use cache::{
    CacheControl, CacheError, CacheLookup, CachedEntry, DEFAULT_MAX_CACHE_BYTES, DiskHttpCache,
};
pub use downloads::{
    DownloadError, DownloadManager, DownloadRecord, DownloadStatus, FALLBACK_FILENAME,
    parse_content_disposition_filename, sanitize_filename,
};
pub use intercept::{
    BlockRule, DEFAULT_MAX_BODY_BYTES, DEFAULT_MAX_LOG_ENTRIES, InterceptDecision, MockResponse,
    MockRule, NetworkEntry, NetworkInterceptor, NetworkLog, ResourceKind, UrlPattern,
};
pub use profile::{
    Bookmark, HistoryItem, PermissionState, ProfileData, ProfileError, ProfileMode, ProfileStore,
    SitePermissions,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    // -------------------------------------------------------------------------
    // DiskHttpCache tests
    // -------------------------------------------------------------------------

    #[test]
    fn cache_control_parses_directives_and_merges_headers() {
        let cc = CacheControl::parse("private, max-age=\"120\", must-revalidate, no-cache");
        assert!(cc.private);
        assert_eq!(cc.max_age, Some(120));
        assert!(cc.must_revalidate);
        assert!(cc.no_cache);
        assert!(!cc.no_store);

        let headers = vec![
            (
                "Cache-Control".to_string(),
                "private, max-age=60".to_string(),
            ),
            ("cache-control".to_string(), "no-store".to_string()),
        ];
        let merged = CacheControl::from_headers(&headers);
        assert!(merged.private);
        assert_eq!(merged.max_age, Some(60));
        assert!(merged.no_store);
    }

    #[test]
    fn cache_freshness_revalidation_and_304_refresh() {
        let dir = tempdir().expect("tempdir");
        let cache = DiskHttpCache::with_default_budget(dir.path()).expect("create cache");

        let site = "https://app.example.com";
        let url = "https://cdn.example.com/bundle.js";
        let headers = vec![
            ("Cache-Control".to_string(), "max-age=60".to_string()),
            ("ETag".to_string(), "\"v1\"".to_string()),
            (
                "Last-Modified".to_string(),
                "Wed, 21 Oct 2026 07:28:00 GMT".to_string(),
            ),
        ];

        assert!(
            cache
                .store_at(site, url, 200, headers, b"console.log(1);".to_vec(), 1_000)
                .expect("store")
        );

        // Fresh before expiry (1_000 + 60 = 1_060)
        match cache.lookup_at(site, url, 1_030).expect("lookup fresh") {
            CacheLookup::Fresh(entry) => {
                assert_eq!(entry.status, 200);
                assert_eq!(entry.body, b"console.log(1);");
                assert_eq!(entry.etag.as_deref(), Some("\"v1\""));
            }
            other => panic!("expected Fresh, got {other:?}"),
        }

        // Stale at expiry -> Revalidate with conditional headers
        match cache.lookup_at(site, url, 1_060).expect("lookup stale") {
            CacheLookup::Revalidate(entry, cond_headers) => {
                assert_eq!(entry.body, b"console.log(1);");
                assert!(
                    cond_headers.contains(&("If-None-Match".to_string(), "\"v1\"".to_string()))
                );
                assert!(cond_headers.contains(&(
                    "If-Modified-Since".to_string(),
                    "Wed, 21 Oct 2026 07:28:00 GMT".to_string(),
                )));
            }
            other => panic!("expected Revalidate, got {other:?}"),
        }

        // Apply HTTP 304 Not Modified with updated max-age and ETag
        let updated = cache
            .apply_not_modified_at(
                site,
                url,
                vec![
                    ("Cache-Control".to_string(), "max-age=300".to_string()),
                    ("ETag".to_string(), "\"v2\"".to_string()),
                ],
                1_065,
            )
            .expect("apply 304")
            .expect("entry exists");
        assert_eq!(updated.etag.as_deref(), Some("\"v2\""));
        assert_eq!(updated.max_age_secs, Some(300));
        assert_eq!(updated.stored_at_epoch_secs, 1_065);

        // Fresh again until 1_065 + 300 = 1_365
        match cache.lookup_at(site, url, 1_200).expect("lookup post-304") {
            CacheLookup::Fresh(entry) => {
                assert_eq!(entry.body, b"console.log(1);");
                assert_eq!(entry.etag.as_deref(), Some("\"v2\""));
            }
            other => panic!("expected Fresh after 304, got {other:?}"),
        }
    }

    #[test]
    fn cache_no_cache_forces_revalidation_even_within_max_age() {
        let dir = tempdir().expect("tempdir");
        let cache = DiskHttpCache::with_default_budget(dir.path()).expect("create cache");

        let headers = vec![
            (
                "Cache-Control".to_string(),
                "no-cache, max-age=3600".to_string(),
            ),
            ("ETag".to_string(), "\"abc\"".to_string()),
        ];
        assert!(
            cache
                .store_at(
                    "https://site.example",
                    "https://site.example/data",
                    200,
                    headers,
                    b"payload".to_vec(),
                    2_000,
                )
                .expect("store")
        );

        match cache
            .lookup_at("https://site.example", "https://site.example/data", 2_001)
            .expect("lookup")
        {
            CacheLookup::Revalidate(_, cond) => {
                assert_eq!(
                    cond,
                    vec![("If-None-Match".to_string(), "\"abc\"".to_string())]
                );
            }
            other => panic!("expected Revalidate for no-cache, got {other:?}"),
        }
    }

    #[test]
    fn cache_partitions_by_top_level_site() {
        let dir = tempdir().expect("tempdir");
        let cache = DiskHttpCache::with_default_budget(dir.path()).expect("create cache");

        let shared_url = "https://cdn.shared.example/lib.js";
        let headers = vec![("Cache-Control".to_string(), "max-age=600".to_string())];

        cache
            .store_at(
                "https://site-a.example/page",
                shared_url,
                200,
                headers.clone(),
                b"body-for-a".to_vec(),
                5_000,
            )
            .expect("store A");
        cache
            .store_at(
                "https://site-b.example/other",
                shared_url,
                200,
                headers,
                b"body-for-b".to_vec(),
                5_000,
            )
            .expect("store B");

        match cache
            .lookup_at("https://site-a.example/different-path", shared_url, 5_010)
            .expect("lookup A")
        {
            CacheLookup::Fresh(entry) => assert_eq!(entry.body, b"body-for-a"),
            other => panic!("expected Fresh for site A, got {other:?}"),
        }

        match cache
            .lookup_at("https://site-b.example", shared_url, 5_010)
            .expect("lookup B")
        {
            CacheLookup::Fresh(entry) => assert_eq!(entry.body, b"body-for-b"),
            other => panic!("expected Fresh for site B, got {other:?}"),
        }

        assert_eq!(
            cache
                .lookup_at("https://site-c.example", shared_url, 5_010)
                .expect("lookup C"),
            CacheLookup::Miss
        );
    }

    #[test]
    fn cache_respects_no_store_and_evicts_oldest_over_budget() {
        let dir = tempdir().expect("tempdir");
        let cache = DiskHttpCache::with_default_budget(dir.path()).expect("create cache");

        // Store an entry first, then confirm a subsequent no-store response refuses and evicts it.
        let ok_headers = vec![("Cache-Control".to_string(), "max-age=60".to_string())];
        assert!(
            cache
                .store_at(
                    "https://bank.example",
                    "https://bank.example/me",
                    200,
                    ok_headers,
                    b"old".to_vec(),
                    100
                )
                .expect("store initial")
        );

        let no_store_headers = vec![("Cache-Control".to_string(), "no-store, private".to_string())];
        assert!(
            !cache
                .store_at(
                    "https://bank.example",
                    "https://bank.example/me",
                    200,
                    no_store_headers,
                    b"secret".to_vec(),
                    101,
                )
                .expect("no-store")
        );
        assert_eq!(
            cache
                .lookup_at("https://bank.example", "https://bank.example/me", 102)
                .expect("lookup after no-store"),
            CacheLookup::Miss
        );

        // Budget eviction test: allow ~2 serialized entries, store 3 -> oldest evicted.
        let small_dir = tempdir().expect("small tempdir");
        let small_cache = DiskHttpCache::new(small_dir.path(), 1_200).expect("small cache");
        let cc = vec![("Cache-Control".to_string(), "max-age=3600".to_string())];

        assert!(
            small_cache
                .store_at(
                    "https://s.example",
                    "https://s.example/1",
                    200,
                    cc.clone(),
                    vec![b'a'; 120],
                    10
                )
                .expect("store 1")
        );
        assert!(
            small_cache
                .store_at(
                    "https://s.example",
                    "https://s.example/2",
                    200,
                    cc.clone(),
                    vec![b'b'; 120],
                    20
                )
                .expect("store 2")
        );
        assert!(
            small_cache
                .store_at(
                    "https://s.example",
                    "https://s.example/3",
                    200,
                    cc,
                    vec![b'c'; 120],
                    30
                )
                .expect("store 3")
        );

        assert!(small_cache.total_bytes().expect("total bytes") <= 1_200);
        assert_eq!(
            small_cache
                .lookup_at("https://s.example", "https://s.example/1", 35)
                .expect("lookup evicted oldest"),
            CacheLookup::Miss
        );
        assert!(matches!(
            small_cache
                .lookup_at("https://s.example", "https://s.example/3", 35)
                .expect("lookup newest"),
            CacheLookup::Fresh(_)
        ));
    }

    // -------------------------------------------------------------------------
    // ProfileStore tests
    // -------------------------------------------------------------------------

    #[test]
    fn profile_persistent_plaintext_and_ephemeral_modes() {
        // Ephemeral mode stays purely in memory
        let mut incognito = ProfileStore::ephemeral();
        assert!(incognito.is_ephemeral());
        assert!(!incognito.is_encrypted());
        assert!(incognito.profile_file_path().is_none());
        incognito.add_bookmark(
            "https://private.example",
            "Private",
            None,
            vec!["temp".to_string()],
        );
        incognito.record_visit("https://private.example", "Private");
        incognito.save().expect("ephemeral save is no-op");
        assert_eq!(incognito.data().bookmarks.len(), 1);
        assert_eq!(incognito.data().history.len(), 1);

        // Persistent plaintext round-trip
        let dir = tempdir().expect("profile dir");
        let mut store = ProfileStore::persistent(dir.path(), None).expect("open persistent");
        store.add_bookmark(
            "https://docs.rs",
            "Docs.rs",
            Some("Rust".to_string()),
            vec!["docs".to_string()],
        );
        store.record_visit("https://docs.rs", "Docs.rs");
        store.record_visit("https://docs.rs", "Docs.rs Home");
        store.set_permissions(
            "https://docs.rs",
            SitePermissions {
                notifications: PermissionState::Deny,
                clipboard_write: PermissionState::Allow,
                ..SitePermissions::default()
            },
        );
        store.set_zoom("https://docs.rs", 1.25);
        store.save().expect("save plaintext");

        let reloaded = ProfileStore::persistent(dir.path(), None).expect("reopen plaintext");
        assert_eq!(reloaded.data().bookmarks.len(), 1);
        assert_eq!(reloaded.data().bookmarks[0].url, "https://docs.rs");
        assert_eq!(reloaded.data().history.len(), 1);
        assert_eq!(reloaded.data().history[0].visit_count, 2);
        assert_eq!(
            reloaded.permissions_for("https://docs.rs").clipboard_write,
            PermissionState::Allow
        );
        assert!((reloaded.zoom_for("https://docs.rs") - 1.25).abs() < f32::EPSILON);
    }

    #[test]
    fn profile_encrypted_roundtrip_and_wrong_passphrase() {
        let dir = tempdir().expect("encrypted profile dir");
        let passphrase = "correct-horse-battery-staple-passphrase".to_string();

        let mut store =
            ProfileStore::persistent(dir.path(), Some(passphrase.clone())).expect("open encrypted");
        assert!(store.is_encrypted());
        store.add_bookmark(
            "https://secret-vault.internal/dashboard",
            "Secret Vault",
            None,
            Vec::new(),
        );
        store.record_visit("https://secret-vault.internal/dashboard", "Secret Vault");
        store.set_zoom("https://secret-vault.internal", 1.5);
        store.save().expect("save encrypted");

        let file_path = store.profile_file_path().expect("profile path");
        let raw_disk = fs::read_to_string(&file_path).expect("read raw file");
        assert!(!raw_disk.contains("secret-vault.internal"));
        assert!(raw_disk.contains("argon2id"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&file_path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Opening without passphrase must fail with PassphraseRequired
        let missing = ProfileStore::persistent(dir.path(), None);
        assert!(matches!(missing, Err(ProfileError::PassphraseRequired)));

        // Opening with wrong passphrase must fail with Crypto error
        let wrong = ProfileStore::persistent(dir.path(), Some("wrong-passphrase".to_string()));
        assert!(matches!(wrong, Err(ProfileError::Crypto(_))));

        // Opening with correct passphrase restores full data
        let loaded =
            ProfileStore::persistent(dir.path(), Some(passphrase)).expect("decrypt profile");
        assert_eq!(loaded.data().bookmarks.len(), 1);
        assert_eq!(
            loaded.data().bookmarks[0].url,
            "https://secret-vault.internal/dashboard"
        );
        assert!((loaded.zoom_for("https://secret-vault.internal") - 1.5).abs() < f32::EPSILON);
    }

    // -------------------------------------------------------------------------
    // DownloadManager tests
    // -------------------------------------------------------------------------

    #[test]
    fn download_content_disposition_and_sanitization() {
        assert_eq!(
            parse_content_disposition_filename("attachment; filename=\"quarterly report.pdf\""),
            Some("quarterly report.pdf".to_string())
        );
        assert_eq!(
            parse_content_disposition_filename(
                "attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E2%9C%93%20report%202026.pdf"
            ),
            Some("✓ report 2026.pdf".to_string())
        );
        assert_eq!(
            parse_content_disposition_filename("attachment; filename=\"a;b.csv\""),
            Some("a;b.csv".to_string())
        );
        assert_eq!(parse_content_disposition_filename("inline"), None);

        // Path traversal, slashes, null/control bytes, leading dots, Windows reserved names
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("..\\..\\Windows\\system.ini"),
            "system.ini"
        );
        assert_eq!(sanitize_filename(".."), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename("../../"), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename(".env"), "env");
        assert_eq!(sanitize_filename("...hidden.txt"), "hidden.txt");
        assert_eq!(sanitize_filename("bad\0name\r\n.txt"), "badname.txt");
        assert_eq!(sanitize_filename("CON"), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename("con.txt"), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename("NUL"), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename("COM1.log"), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename("LPT9"), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename("   "), FALLBACK_FILENAME);
    }

    #[test]
    fn download_manager_deduplicates_and_prevents_traversal() {
        let dir = tempdir().expect("download dir");
        let mut mgr = DownloadManager::new(dir.path()).expect("create download manager");

        // Malicious Content-Disposition path traversal is sanitized inside download_dir
        let rec1 = mgr
            .save_bytes(
                "https://files.example/get",
                None,
                Some("attachment; filename=\"../../etc/report.pdf\""),
                b"%PDF-1.7 first",
            )
            .expect("save 1");
        assert_eq!(rec1.id, 1);
        assert_eq!(rec1.filename, "report.pdf");
        assert_eq!(rec1.path, dir.path().join("report.pdf"));
        assert_eq!(rec1.bytes, 14);
        assert_eq!(rec1.status, DownloadStatus::Completed);

        // Second save with same filename auto-deduplicates to `report (1).pdf`
        let rec2 = mgr
            .save_bytes(
                "https://files.example/get",
                Some("report.pdf"),
                None,
                b"%PDF-1.7 second",
            )
            .expect("save 2");
        assert_eq!(rec2.id, 2);
        assert_eq!(rec2.filename, "report (1).pdf");
        assert_eq!(rec2.path, dir.path().join("report (1).pdf"));

        // Third save auto-deduplicates to `report (2).pdf`
        let rec3 = mgr
            .save_bytes(
                "https://files.example/downloads/report.pdf",
                None,
                None,
                b"%PDF-1.7 third",
            )
            .expect("save 3");
        assert_eq!(rec3.id, 3);
        assert_eq!(rec3.filename, "report (2).pdf");

        // Extensionless deduplication
        let note1 = mgr
            .save_bytes("https://files.example/README", None, None, b"v1")
            .expect("note 1");
        let note2 = mgr
            .save_bytes("https://files.example/README", None, None, b"v2")
            .expect("note 2");
        assert_eq!(note1.filename, "README");
        assert_eq!(note2.filename, "README (1)");

        assert_eq!(mgr.list().len(), 5);
        assert_eq!(
            mgr.get(2).map(|r| r.filename.as_str()),
            Some("report (1).pdf")
        );
        assert_eq!(fs::read(&rec1.path).expect("read 1"), b"%PDF-1.7 first");
        assert_eq!(fs::read(&rec2.path).expect("read 2"), b"%PDF-1.7 second");
    }

    // -------------------------------------------------------------------------
    // NetworkInterceptor & NetworkLog tests
    // -------------------------------------------------------------------------

    #[test]
    fn url_pattern_and_interceptor_block_mock_allow() {
        let tracker = UrlPattern::new("*://*.doubleclick.net/*");
        assert!(tracker.matches("https://ad.doubleclick.net/tag.js"));
        assert!(tracker.matches("https://doubleclick.net/pixel"));
        assert!(!tracker.matches("https://notdoubleclick.net/tag.js"));

        let png = UrlPattern::new("*.png");
        assert!(png.matches("https://cdn.example.com/assets/logo.png"));
        assert!(!png.matches("https://cdn.example.com/assets/logo.jpg"));

        let substr = UrlPattern::new("telemetry/events");
        assert!(substr.matches("https://api.example.com/v1/telemetry/events?id=7"));
        assert!(!substr.matches("https://api.example.com/v1/users"));

        let mut interceptor = NetworkInterceptor::new();
        interceptor.block_url("*://*.doubleclick.net/*", "tracker blocked");
        interceptor.add_block_rule(BlockRule::for_kinds(
            "*.png",
            vec![ResourceKind::Image],
            "images disabled",
        ));
        interceptor.mock_url(
            "https://api.example.com/v1/config*",
            MockResponse::json(200, r#"{"feature":true}"#),
        );

        assert_eq!(
            interceptor.decide(
                "https://stats.doubleclick.net/r/collect",
                ResourceKind::Fetch
            ),
            InterceptDecision::Block("tracker blocked".to_string())
        );
        assert_eq!(
            interceptor.decide("https://example.com/hero.png", ResourceKind::Image),
            InterceptDecision::Block("images disabled".to_string())
        );
        // Same `.png` URL as Document is not matched by the Image-only rule
        assert_eq!(
            interceptor.decide("https://example.com/hero.png", ResourceKind::Document),
            InterceptDecision::Allow
        );
        match interceptor.decide(
            "https://api.example.com/v1/config?env=dev",
            ResourceKind::Fetch,
        ) {
            InterceptDecision::Mock(resp) => {
                assert_eq!(resp.status, 200);
                assert_eq!(resp.body, br#"{"feature":true}"#);
            }
            other => panic!("expected Mock, got {other:?}"),
        }
        assert_eq!(
            interceptor.decide("https://example.com/index.html", ResourceKind::Document),
            InterceptDecision::Allow
        );
    }

    #[test]
    fn network_log_ring_buffer_body_cap_and_filtering() {
        let mut log = NetworkLog::with_limits(3, 8);
        assert!(log.is_empty());

        let make_entry =
            |url: &str, status: Option<u16>, blocked: bool, body: Option<Vec<u8>>| NetworkEntry {
                id: 0,
                method: "GET".to_string(),
                url: url.to_string(),
                resource_kind: ResourceKind::Fetch,
                status,
                request_headers: vec![("accept".to_string(), "*/*".to_string())],
                response_headers: Vec::new(),
                mime_type: Some("application/json".to_string()),
                duration_ms: 12,
                blocked,
                body,
            };

        let id1 = log.record(make_entry(
            "https://example.com/1",
            Some(200),
            false,
            Some(b"0123456789abcdef".to_vec()),
        ));
        let id2 = log.record(make_entry(
            "https://api.example.com/items",
            Some(200),
            false,
            Some(b"ok".to_vec()),
        ));
        let id3 = log.record(make_entry(
            "https://api.example.com/missing",
            Some(404),
            false,
            None,
        ));
        assert_eq!(log.len(), 3);
        // Body capped at 8 bytes
        assert_eq!(log.get_body(id1), Some(&b"01234567"[..]));

        // Recording a 4th entry evicts the oldest (id1)
        let id4 = log.record(make_entry(
            "https://ads.doubleclick.net/x",
            None,
            true,
            None,
        ));
        assert_eq!(log.len(), 3);
        assert!(log.get(id1).is_none());
        assert_eq!(log.get_body(id2), Some(&b"ok"[..]));
        assert!(log.get(id4).is_some_and(|e| e.blocked));

        // Filter by URL substring, status, and limit
        let api_entries = log.list(Some("api.example.com"), None, None);
        assert_eq!(api_entries.len(), 2);

        let only_404 = log.list(Some("api.example.com"), Some(404), None);
        assert_eq!(only_404.len(), 1);
        assert_eq!(only_404[0].id, id3);

        let limited = log.list(None, None, Some(2));
        assert_eq!(limited.len(), 2);

        log.clear();
        assert!(log.is_empty());

        // Verify default constants
        let default_log = NetworkLog::new();
        assert_eq!(default_log.max_entries(), 500);
        assert_eq!(default_log.max_body_bytes(), 256 * 1024);
    }
}
