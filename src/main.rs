use anyhow::Result;
use clap::{Parser, Subcommand};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use thalora::{engine, protocols};

use protocols::mcp_server::McpServer;

/// Global flag to signal shutdown
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Request shutdown
fn request_shutdown() {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

/// Install a custom panic hook that logs panics to stderr instead of crashing
/// This helps prevent "broken pipe" errors when panics occur in async tasks
fn install_panic_hook() {
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |panic_info| {
        // Log the panic to stderr with full details
        let location = panic_info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "unknown location".to_string());

        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic payload".to_string()
        };

        eprintln!("╔══════════════════════════════════════════════════════════════╗");
        eprintln!("║                    🚨 PANIC CAUGHT 🚨                        ║");
        eprintln!("╠══════════════════════════════════════════════════════════════╣");
        eprintln!("║ Location: {}", location);
        eprintln!("║ Message: {}", payload);
        eprintln!("╚══════════════════════════════════════════════════════════════╝");

        // Also call the default hook for backtrace if RUST_BACKTRACE is set
        if std::env::var("RUST_BACKTRACE").is_ok() {
            default_hook(panic_info);
        }
    }));
}

#[derive(Parser)]
#[command(name = "thalora")]
#[command(about = "Pure Rust headless browser for AI models with MCP integration")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Enable BrainClaw preset when running without a subcommand.
    /// Enables scraping + search + sessions + CDP with agent-friendly aliases.
    /// Equivalent to setting THALORA_PRESET=brainclaw.
    #[arg(
        long = "brainclaw",
        help = "Enable BrainClaw preset (full feature set + agent-friendly aliases)"
    )]
    brainclaw: bool,
}

#[derive(Subcommand)]
enum Commands {
    /// Run as MCP server (default mode)
    Server {
        /// MCP mode: 'minimal' for basic scraping (default), 'full' for all features
        #[arg(long, default_value = "minimal")]
        mcp_mode: String,

        /// Enable BrainClaw preset: scraping + search + sessions + CDP with agent-friendly aliases.
        /// Equivalent to setting THALORA_PRESET=brainclaw.
        #[arg(
            long = "brainclaw",
            help = "Enable BrainClaw preset (scraping + search + sessions + CDP + agent-friendly aliases)"
        )]
        brainclaw: bool,

        /// Transport: 'stdio' (default) or 'http'
        #[arg(long = "transport", default_value = "stdio")]
        transport: String,

        /// Host to bind to (HTTP transport only; defaults to loopback 127.0.0.1)
        #[arg(long = "host", default_value = "127.0.0.1")]
        host: String,

        /// Port to listen on (HTTP transport only)
        #[arg(long = "port", default_value_t = 8080u16)]
        port: u16,

        /// Bearer token required on HTTP MCP requests (or set THALORA_MCP_TOKEN;
        /// required for non-loopback binds unless --allow-insecure-remote is set)
        #[arg(long = "auth-token")]
        auth_token: Option<String>,

        /// Explicitly allow binding HTTP transport to a non-loopback address without
        /// bearer authentication (or set THALORA_ALLOW_INSECURE_HTTP=1)
        #[arg(long = "allow-insecure-remote")]
        allow_insecure_remote: bool,
    },
    /// Run as browser session process
    Session {
        /// Session identifier
        #[arg(long)]
        session_id: String,
        /// Unix socket path for communication
        #[arg(long)]
        socket_path: String,
        /// Whether this is a persistent session
        #[arg(long)]
        persistent: bool,
    },
    /// Run as display server for remote browser UI
    DisplayServer {
        /// Port to listen on
        #[arg(long, default_value = "9090")]
        port: u16,
        /// Host to bind to
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
    },
    /// Run Chrome DevTools Protocol (CDP) WebSocket server for Playwright/Puppeteer
    Cdp {
        /// Port to listen on
        #[arg(long, default_value_t = 9222u16)]
        port: u16,
        /// Host to bind to (defaults to loopback 127.0.0.1)
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Install custom panic hook early to catch all panics
    install_panic_hook();

    let cli = Cli::parse();

    if std::env::var("THALORA_SILENT").is_err() {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .init();

        let js = engine::browser::page_js::JsSettings::from_env();
        if js.enabled {
            tracing::info!(
                "Page JavaScript: V8 (script timeout {} ms)",
                js.script_timeout.as_millis()
            );
        } else {
            tracing::info!("Page JavaScript: disabled (THALORA_JS=0); pages are static HTML");
        }
    } else {
        // Still configure tracing but silent
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
            .init();
    }

    // Set up signal handling for graceful shutdown
    let shutdown_signal = setup_signal_handler();

    match cli.command {
        Some(Commands::Session {
            session_id,
            socket_path,
            persistent,
        }) => {
            // Run as browser session process with signal handling
            tokio::select! {
                result = run_browser_session(session_id, socket_path, persistent) => result,
                _ = shutdown_signal => {
                    eprintln!("🛑 Session received shutdown signal");
                    Ok(())
                }
            }
        }
        Some(Commands::DisplayServer { port, host }) => {
            // Run as display server
            run_display_server(host, port).await
        }
        Some(Commands::Cdp { port, host }) => {
            protocols::cdp_bridge::run_cdp_server(host, port).await
        }
        Some(Commands::Server {
            mcp_mode,
            brainclaw,
            transport,
            host,
            port,
            auth_token,
            allow_insecure_remote,
        }) => {
            // Run as MCP server with specified mode
            // SAFETY: This is called at program startup before any threads are spawned
            unsafe { std::env::set_var("THALORA_MCP_MODE", &mcp_mode) };
            if brainclaw {
                // SAFETY: called at startup before any threads are spawned
                unsafe { std::env::set_var("THALORA_PRESET", "brainclaw") };
                eprintln!(
                    "🚀 Starting Thalora MCP Server in '{}' mode [BrainClaw preset] [{transport}]",
                    mcp_mode
                );
            } else {
                eprintln!(
                    "🚀 Starting Thalora MCP Server in '{}' mode [{transport}]",
                    mcp_mode
                );
            }

            if transport == "http" {
                #[cfg(feature = "http-transport")]
                {
                    let mut config =
                        protocols::mcp_server::http_transport::HttpTransportConfig::from_env(
                            host, port,
                        );
                    if let Some(token) = auth_token
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                    {
                        config.auth_token = Some(token);
                    }
                    if allow_insecure_remote {
                        config.allow_insecure_remote = true;
                    }
                    tokio::select! {
                        result = protocols::mcp_server::http_transport::run_http_transport_with_config(config) => result,
                        _ = shutdown_signal => {
                            eprintln!("🛑 MCP Server received shutdown signal");
                            Ok(())
                        }
                    }
                }
                #[cfg(not(feature = "http-transport"))]
                {
                    anyhow::bail!("HTTP transport not compiled in (missing http-transport feature)")
                }
            } else {
                let server = McpServer::new();

                // Run server with signal handling
                tokio::select! {
                    result = server.run() => result,
                    _ = shutdown_signal => {
                        eprintln!("🛑 MCP Server received shutdown signal");
                        request_shutdown();
                        Ok(())
                    }
                }
            }
        }
        None => {
            // Run as MCP server (default mode - minimal unless THALORA_MCP_MODE is set)
            let mcp_mode =
                std::env::var("THALORA_MCP_MODE").unwrap_or_else(|_| "minimal".to_string());
            // SAFETY: This is called at program startup before any threads are spawned
            unsafe { std::env::set_var("THALORA_MCP_MODE", &mcp_mode) };
            if cli.brainclaw {
                // SAFETY: called at startup before any threads are spawned
                unsafe { std::env::set_var("THALORA_PRESET", "brainclaw") };
                eprintln!(
                    "🚀 Starting Thalora MCP Server in '{}' mode [BrainClaw preset]",
                    mcp_mode
                );
            } else {
                eprintln!("🚀 Starting Thalora MCP Server in '{}' mode", mcp_mode);
            }

            let server = McpServer::new();

            // Run server with signal handling
            tokio::select! {
                result = server.run() => result,
                _ = shutdown_signal => {
                    eprintln!("🛑 MCP Server received shutdown signal");
                    request_shutdown();
                    Ok(())
                }
            }
        }
    }
}

/// Set up signal handlers for graceful shutdown
async fn setup_signal_handler() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm =
            signal(SignalKind::terminate()).expect("Failed to set up SIGTERM handler");
        let mut sigint = signal(SignalKind::interrupt()).expect("Failed to set up SIGINT handler");
        let mut sighup = signal(SignalKind::hangup()).expect("Failed to set up SIGHUP handler");

        tokio::select! {
            _ = sigterm.recv() => {
                eprintln!("📡 Received SIGTERM");
            }
            _ = sigint.recv() => {
                eprintln!("📡 Received SIGINT");
            }
            _ = sighup.recv() => {
                eprintln!("📡 Received SIGHUP");
            }
        }
    }

    #[cfg(not(unix))]
    {
        // On non-Unix systems, just wait for Ctrl+C
        tokio::signal::ctrl_c()
            .await
            .expect("Failed to set up Ctrl+C handler");
        eprintln!("📡 Received Ctrl+C");
    }
}

/// Run as browser session process
async fn run_browser_session(
    session_id: String,
    socket_path: String,
    persistent: bool,
) -> Result<()> {
    use anyhow::Context;
    use engine::browser::{BrowserThread, HeadlessWebBrowser};
    use futures::FutureExt;
    use protocols::session_manager::{BrowserCommand, BrowserResponse};
    use std::rc::Rc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, split};
    use tokio::net::{UnixListener, UnixStream};
    use tracing::{debug, error, info};

    /// Browser session handler (moved from separate binary)
    struct BrowserSessionHandler {
        session_id: String,
        browser: BrowserThread,
        _persistent: bool,
    }

    impl BrowserSessionHandler {
        fn new(session_id: String, persistent: bool) -> Result<Self> {
            // The browser lives on its own thread (see BrowserThread)
            let browser = BrowserThread::spawn(&session_id)?;

            Ok(Self {
                session_id,
                browser,
                _persistent: persistent,
            })
        }

        /// Handle a browser command and return a response
        async fn handle_command(&self, command: BrowserCommand) -> BrowserResponse {
            debug!("Handling command: {:?}", command);

            match command {
                BrowserCommand::Navigate { url } => match self.navigate(&url).await {
                    Ok(content) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "content": content,
                            "url": url
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to navigate to {}: {}", url, e),
                    },
                },

                BrowserCommand::NavigateBack => match self.go_back().await {
                    Ok(Some(url)) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "navigated": true,
                            "url": url
                        }),
                    },
                    Ok(None) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "navigated": false,
                            "reason": "At beginning of history"
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to navigate back: {}", e),
                    },
                },

                BrowserCommand::NavigateForward => match self.go_forward().await {
                    Ok(Some(url)) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "navigated": true,
                            "url": url
                        }),
                    },
                    Ok(None) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "navigated": false,
                            "reason": "At end of history"
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to navigate forward: {}", e),
                    },
                },

                BrowserCommand::Reload => match self.reload().await {
                    Ok(content) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "reloaded": true,
                            "content_length": content.len()
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to reload page: {}", e),
                    },
                },

                BrowserCommand::Stop => {
                    // For a headless browser, stop is largely a no-op since we don't have
                    // persistent async loading in the same way graphical browsers do
                    BrowserResponse::Success {
                        data: serde_json::json!({
                            "stopped": true
                        }),
                    }
                }

                BrowserCommand::ExecuteJs { code } => match self.execute_javascript(&code).await {
                    Ok(result) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "result": result
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to execute JavaScript: {}", e),
                    },
                },

                BrowserCommand::GetContent => match self.get_page_content().await {
                    Ok(content) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "content": content
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to get page content: {}", e),
                    },
                },

                BrowserCommand::Click { selector } => match self.click_element(&selector).await {
                    Ok(success) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "clicked": success,
                            "selector": selector
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to click element {}: {}", selector, e),
                    },
                },

                BrowserCommand::Fill { selector, value } => {
                    match self.fill_element(&selector, &value).await {
                        Ok(success) => BrowserResponse::Success {
                            data: serde_json::json!({
                                "filled": success,
                                "selector": selector,
                                "value": value
                            }),
                        },
                        Err(e) => BrowserResponse::Error {
                            message: format!("Failed to fill element {}: {}", selector, e),
                        },
                    }
                }

                BrowserCommand::Screenshot => BrowserResponse::Success {
                    data: serde_json::json!({
                        "screenshot": "Not implemented yet",
                        "note": "Screenshot functionality will be implemented in a future update"
                    }),
                },

                BrowserCommand::GetCookies => match self.get_cookies().await {
                    Ok(cookies) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "cookies": cookies
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to get cookies: {}", e),
                    },
                },

                BrowserCommand::SetCookies { cookies } => match self.set_cookies(cookies).await {
                    Ok(count) => BrowserResponse::Success {
                        data: serde_json::json!({
                            "set_count": count
                        }),
                    },
                    Err(e) => BrowserResponse::Error {
                        message: format!("Failed to set cookies: {}", e),
                    },
                },

                BrowserCommand::Close => {
                    info!("Received close command for session: {}", self.session_id);
                    BrowserResponse::Success {
                        data: serde_json::json!({
                            "closed": true,
                            "session_id": self.session_id
                        }),
                    }
                }
            }
        }

        /// Run `f` against the browser on its own thread.
        // Runs on the browser's own thread, one job at a time (see BrowserThread)
        #[allow(clippy::await_holding_lock)]
        async fn with_browser<R, F>(&self, f: F) -> Result<R>
        where
            R: Send + 'static,
            F: for<'a> FnOnce(
                    &'a mut HeadlessWebBrowser,
                ) -> futures::future::LocalBoxFuture<'a, Result<R>>
                + Send
                + 'static,
        {
            self.browser
                .call(move |browser| {
                    async move {
                        let mut guard = browser
                            .lock()
                            .map_err(|_| anyhow::anyhow!("Failed to acquire browser lock"))?;
                        f(&mut guard).await
                    }
                    .boxed_local()
                })
                .await?
        }

        /// Navigate to a URL
        async fn navigate(&self, url: &str) -> Result<String> {
            let url = url.to_string();
            self.with_browser(move |browser| {
                async move {
                    browser
                        .navigate_to(&url)
                        .await
                        .context("Failed to navigate")
                }
                .boxed_local()
            })
            .await
        }

        /// Go back in navigation history
        async fn go_back(&self) -> Result<Option<String>> {
            self.with_browser(|browser| {
                async move { browser.go_back().await.context("Failed to go back") }.boxed_local()
            })
            .await
        }

        /// Go forward in navigation history
        async fn go_forward(&self) -> Result<Option<String>> {
            self.with_browser(|browser| {
                async move { browser.go_forward().await.context("Failed to go forward") }
                    .boxed_local()
            })
            .await
        }

        /// Reload the current page
        async fn reload(&self) -> Result<String> {
            self.with_browser(|browser| {
                async move { browser.reload().await.context("Failed to reload") }.boxed_local()
            })
            .await
        }

        /// Evaluate JavaScript in the current page; the completion value as
        /// JSON (a returned promise is awaited)
        async fn execute_javascript(&self, code: &str) -> Result<serde_json::Value> {
            let code = code.to_string();
            self.with_browser(move |browser| {
                async move { browser.evaluate_javascript(&code).await }.boxed_local()
            })
            .await
        }

        /// Get page content
        async fn get_page_content(&self) -> Result<String> {
            self.with_browser(|browser| {
                let content = browser.get_current_content();
                async move { Ok(content) }.boxed_local()
            })
            .await
        }

        /// Click an element: performs the click's default action (submit a
        /// form, follow a link, toggle a checkbox)
        async fn click_element(&self, selector: &str) -> Result<bool> {
            let selector = selector.to_string();
            self.with_browser(move |browser| {
                async move { Ok(browser.click_element(&selector).await?.success) }.boxed_local()
            })
            .await
        }

        /// Fill a form field (the value is sent when its form is submitted)
        async fn fill_element(&self, selector: &str, value: &str) -> Result<bool> {
            let selector = selector.to_string();
            let value = value.to_string();
            self.with_browser(move |browser| {
                async move {
                    Ok(browser
                        .type_text_into_element(&selector, &value, true)
                        .await?
                        .success)
                }
                .boxed_local()
            })
            .await
        }

        /// Get the cookies ("name=value") the browser would send to the current page
        async fn get_cookies(&self) -> Result<Vec<String>> {
            self.with_browser(|browser| {
                let header = browser
                    .get_current_url()
                    .and_then(|url| browser.get_cookie_header(&url))
                    .unwrap_or_default();
                let cookies = header
                    .split(';')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                async move { Ok(cookies) }.boxed_local()
            })
            .await
        }

        /// Set cookies for the current page's host
        async fn set_cookies(&self, cookies: Vec<String>) -> Result<usize> {
            self.with_browser(move |browser| {
                let host = browser
                    .get_current_url()
                    .and_then(|url| url::Url::parse(&url).ok())
                    .and_then(|url| url.host_str().map(str::to_string));
                let result = match host {
                    Some(host) => Ok(cookies
                        .iter()
                        .filter(|cookie| browser.set_cookie(&host, cookie).is_ok())
                        .count()),
                    None => Err(anyhow::anyhow!("No page loaded")),
                };
                async move { result }.boxed_local()
            })
            .await
        }
    }

    /// Handle a single connection from the session manager
    async fn handle_connection(
        stream: UnixStream,
        handler: Rc<BrowserSessionHandler>,
    ) -> Result<()> {
        let (reader, writer) = split(stream);
        let mut reader = BufReader::new(reader);
        let mut writer = writer;

        loop {
            let mut line = String::new();
            match reader.read_line(&mut line).await {
                Ok(0) => break, // Connection closed
                Ok(_) => {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }

                    // Parse command
                    match serde_json::from_str::<BrowserCommand>(line) {
                        Ok(command) => {
                            // Handle close command specially
                            let should_exit = matches!(command, BrowserCommand::Close);

                            // Process command
                            let response = handler.handle_command(command).await;

                            // Send response
                            let response_json = serde_json::to_string(&response)
                                .context("Failed to serialize response")?;

                            writer
                                .write_all(response_json.as_bytes())
                                .await
                                .context("Failed to write response")?;
                            writer
                                .write_all(b"\n")
                                .await
                                .context("Failed to write newline")?;

                            // Exit if close command was received
                            if should_exit {
                                info!("Closing session: {}", handler.session_id);
                                break;
                            }
                        }
                        Err(e) => {
                            error!("Failed to parse command: {}", e);
                            let error_response = BrowserResponse::Error {
                                message: format!("Invalid command: {}", e),
                            };

                            let response_json = serde_json::to_string(&error_response)
                                .context("Failed to serialize error response")?;

                            writer
                                .write_all(response_json.as_bytes())
                                .await
                                .context("Failed to write error response")?;
                            writer
                                .write_all(b"\n")
                                .await
                                .context("Failed to write newline")?;
                        }
                    }
                }
                Err(e) => {
                    error!("Failed to read from connection: {}", e);
                    break;
                }
            }
        }

        Ok(())
    }

    info!("Starting browser session: {}", session_id);
    info!("Socket path: {}", socket_path);
    info!("Persistent: {}", persistent);

    // Create session handler
    let handler = Rc::new(BrowserSessionHandler::new(session_id.clone(), persistent)?);

    // Remove existing socket file if it exists
    if std::path::Path::new(&socket_path).exists() {
        std::fs::remove_file(&socket_path).context("Failed to remove existing socket file")?;
    }

    // Create Unix socket listener
    let listener = UnixListener::bind(&socket_path).context("Failed to bind Unix socket")?;

    info!("Browser session listening on socket: {}", socket_path);

    // Handle incoming connections sequentially (avoiding Send requirements)
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                if let Err(e) = handle_connection(stream, handler.clone()).await {
                    error!(
                        "Error handling connection for session {}: {}",
                        session_id, e
                    );
                }
            }
            Err(e) => {
                error!("Failed to accept connection: {}", e);
                break;
            }
        }
    }

    info!("Browser session {} shutting down", session_id);
    Ok(())
}

/// Run as display server for remote browser UI
async fn run_display_server(host: String, port: u16) -> Result<()> {
    use anyhow::Context;
    use protocols::{DisplayServer, SessionManager};
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tracing::info;

    info!("Starting Thalora Display Server");
    info!("Listening on {}:{}", host, port);

    // Parse socket address
    let addr: SocketAddr = format!("{}:{}", host, port)
        .parse()
        .context("Failed to parse socket address")?;

    // Create session manager
    let session_manager = Arc::new(SessionManager::new()?);

    // Create display server
    let display_server = DisplayServer::new(session_manager);

    // Start server (this runs indefinitely)
    info!("Display server ready to accept connections");
    display_server.start(addr).await?;

    Ok(())
}
