//! The loopback redirect listener that catches the authorization code.
//!
//! When the browser runs on another machine its redirect never reaches the
//! listener, so the address it failed to load can be pasted at the terminal
//! instead. Whichever arrives first wins.
//!
//! A pre-registered client can only use the redirect URIs registered with
//! it, so it binds the fixed [`CALLBACK_PORTS`] in order. A client `otl`
//! registers itself binds an ephemeral port and registers that exact URI.
//!
//! The listener binds `127.0.0.1` literally: `localhost` may resolve to
//! `::1`, and `0.0.0.0` would expose the authorization code to the network.

use std::io::BufRead;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use reqwest::Url;

use crate::auth::callback_request::{handle, judge_paste};
use crate::auth::error::OAuthError;

/// Loopback address the callback listener binds. Literal, never resolved.
pub const CALLBACK_HOST: &str = "127.0.0.1";

/// Path the authorization server redirects to.
pub const CALLBACK_PATH: &str = "/callback";

/// The documented fixed callback ports, tried in order.
///
/// A public contract: pre-registered applications allow these redirect URIs,
/// so entries may be appended but never renumbered.
pub const CALLBACK_PORTS: &[u16] = &[8586, 18586, 28586, 38586];

/// How long `otl auth login` waits for the browser to come back.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(240);

/// How often the listener is polled while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Total time one connection gets to deliver its whole request line.
///
/// A total budget, not a per-read timeout: a peer drip-feeding one byte at a
/// time never trips a per-read timeout and would hold its handler for hours.
const REQUEST_BUDGET: Duration = Duration::from_secs(2);

/// Total request-line budget for a connection served while at capacity.
///
/// Tiny: on loopback a real callback's bytes are already buffered when the
/// connection is accepted.
const SATURATED_REQUEST_BUDGET: Duration = Duration::from_millis(50);

/// Most connections served on their own thread at once.
///
/// A ceiling on threads, not connections: beyond it a connection is served
/// inline with [`SATURATED_REQUEST_BUDGET`], because a dropped connection
/// may be the callback and a browser does not retry it.
const MAX_LIVE_HANDLERS: usize = 64;

/// Every redirect URI an administrator must allow when pre-registering an
/// application, in the order `otl` tries them.
pub fn documented_redirect_uris() -> Vec<String> {
    CALLBACK_PORTS
        .iter()
        .map(|port| format!("http://{CALLBACK_HOST}:{port}{CALLBACK_PATH}"))
        .collect()
}

/// The port of a redirect URI this CLI produced.
pub fn port_of(redirect_uri: &str) -> Option<u16> {
    Url::parse(redirect_uri).ok()?.port()
}

/// A bound loopback listener plus the exact redirect URI it answers on.
#[derive(Debug)]
pub struct CallbackServer {
    listener: TcpListener,
    redirect_uri: String,
    /// Connections currently being served on their own thread.
    live: Arc<AtomicUsize>,
}

impl CallbackServer {
    /// Bind the first free port from [`CALLBACK_PORTS`].
    pub fn bind_fixed() -> Result<Self, OAuthError> {
        for port in CALLBACK_PORTS {
            if let Ok(server) = Self::bind_port(*port) {
                return Ok(server);
            }
        }
        Err(OAuthError::NoCallbackPort {
            ports: CALLBACK_PORTS
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        })
    }

    /// Bind an ephemeral port chosen by the operating system.
    ///
    /// Used on the dynamic-registration path, where the exact redirect URI
    /// is registered after the port is known.
    pub fn bind_ephemeral() -> Result<Self, OAuthError> {
        Self::bind_port(0).map_err(|_| OAuthError::NoCallbackPort {
            ports: "an ephemeral port".to_string(),
        })
    }

    /// Bind one specific port.
    pub fn bind_port(port: u16) -> Result<Self, OAuthError> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = TcpListener::bind(address).map_err(|error| OAuthError::Callback {
            reason: format!("cannot listen on {CALLBACK_HOST}:{port} ({error})"),
        })?;
        let bound = listener
            .local_addr()
            .map_err(|error| OAuthError::Callback {
                reason: format!("cannot read the bound port ({error})"),
            })?;
        listener
            .set_nonblocking(true)
            .map_err(|error| OAuthError::Callback {
                reason: format!("cannot poll the callback listener ({error})"),
            })?;
        Ok(Self {
            listener,
            redirect_uri: format!("http://{CALLBACK_HOST}:{}{CALLBACK_PATH}", bound.port()),
            live: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// The exact redirect URI to send in the authorization request, and to
    /// register with a dynamically created client.
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// Wait for the redirect, or for its address pasted on `pasted`, and
    /// return its authorization code.
    ///
    /// `state` is compared before the code is read out of the query, so a
    /// redirect from another login attempt never has its code exchanged.
    ///
    /// Each connection is served on its own thread, so a silent peer (any
    /// local user can connect to 127.0.0.1) cannot hold up the real
    /// redirect. A flood can delay the callback, bounded by the listen
    /// backlog times [`SATURATED_REQUEST_BUDGET`], but cannot make it go
    /// unread.
    pub fn wait_for_code(
        &self,
        state: &str,
        timeout: Duration,
        pasted: impl BufRead + Send + 'static,
    ) -> Result<String, OAuthError> {
        let deadline = Instant::now() + timeout;
        let (sender, outcomes) = mpsc::channel();
        read_pastes(pasted, state, sender.clone());
        while Instant::now() < deadline {
            if let Some(outcome) = collect(&outcomes) {
                return outcome;
            }
            let Some(stream) = self.accept_now()? else {
                std::thread::sleep(POLL_INTERVAL);
                continue;
            };
            self.serve(stream, state, &sender);
        }
        // Drain anything a handler produced in the final moments.
        collect(&outcomes).unwrap_or(Err(OAuthError::CallbackTimeout {
            seconds: timeout.as_secs(),
        }))
    }

    /// Serve one connection, on a worker thread if there is room.
    ///
    /// Nothing is dropped unread: at capacity, or if a thread cannot be
    /// spawned, the connection is served inline with the smaller
    /// [`SATURATED_REQUEST_BUDGET`].
    fn serve(
        &self,
        stream: TcpStream,
        state: &str,
        sender: &mpsc::Sender<Result<String, OAuthError>>,
    ) {
        if self.live.load(Ordering::SeqCst) < MAX_LIVE_HANDLERS
            && self.spawn(&stream, state, sender)
        {
            return;
        }
        if let Some(outcome) = handle(&stream, state, SATURATED_REQUEST_BUDGET) {
            let _ = sender.send(outcome);
        }
    }

    /// Try to hand a connection to a worker thread; `false` if not spawned.
    fn spawn(
        &self,
        stream: &TcpStream,
        state: &str,
        sender: &mpsc::Sender<Result<String, OAuthError>>,
    ) -> bool {
        let Ok(stream) = stream.try_clone() else {
            return false;
        };
        self.live.fetch_add(1, Ordering::SeqCst);
        let expected = state.to_string();
        let sender = sender.clone();
        let held = Arc::clone(&self.live);
        let spawned = std::thread::Builder::new()
            .name("otl-oauth-callback".to_string())
            .spawn(move || {
                if let Some(outcome) = handle(&stream, &expected, REQUEST_BUDGET) {
                    // A departed receiver just means the login already
                    // finished; there is nothing left to report to.
                    let _ = sender.send(outcome);
                }
                held.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.live.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// How many connections are being served on their own thread.
    #[cfg(test)]
    fn live_handlers(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Accept a connection if one is waiting, without blocking.
    fn accept_now(&self) -> Result<Option<TcpStream>, OAuthError> {
        match self.listener.accept() {
            Ok((stream, _)) => {
                // Blocking from here on; the request-line budget bounds reads.
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_write_timeout(Some(REQUEST_BUDGET));
                Ok(Some(stream))
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(OAuthError::Callback {
                reason: format!("cannot accept the browser redirect ({error})"),
            }),
        }
    }
}

/// Judge each pasted line on a detached thread, one more producer for the
/// wait.
///
/// Never joined: it ends at the first verdict, or quietly at EOF or a read
/// error, and the listener keeps waiting either way.
fn read_pastes(
    pasted: impl BufRead + Send + 'static,
    state: &str,
    sender: mpsc::Sender<Result<String, OAuthError>>,
) {
    let expected = state.to_string();
    // Without the thread the browser redirect still works, so a failed
    // spawn only costs the paste.
    let _ = std::thread::Builder::new()
        .name("otl-oauth-paste".to_string())
        .spawn(move || {
            for line in pasted.split(b'\n') {
                let Ok(line) = line else { return };
                if let Some(outcome) = judge_paste(&String::from_utf8_lossy(&line), &expected) {
                    let _ = sender.send(outcome);
                    return;
                }
            }
        });
}

/// Take the first outcome a handler has produced, if any.
fn collect(
    outcomes: &mpsc::Receiver<Result<String, OAuthError>>,
) -> Option<Result<String, OAuthError>> {
    outcomes.try_recv().ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_fixed_port_list_is_the_documented_contract() {
        // Renumbering these would silently break every application an
        // administrator has already registered.
        assert_eq!(CALLBACK_PORTS, &[8586, 18586, 28586, 38586]);
    }

    #[test]
    fn an_ephemeral_bind_reports_the_port_it_actually_got() {
        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let uri = server.redirect_uri();
        assert!(uri.starts_with("http://127.0.0.1:"), "{uri}");
        assert!(uri.ends_with(CALLBACK_PATH), "{uri}");
        let port: u16 = uri
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches(CALLBACK_PATH)
            .parse()
            .expect("a numeric port");
        assert_ne!(port, 0, "an ephemeral bind must report the real port");
    }

    #[test]
    fn binding_a_taken_port_fails_instead_of_sharing_it() {
        let first = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port: u16 = first
            .redirect_uri()
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches(CALLBACK_PATH)
            .parse()
            .unwrap();
        assert!(
            CallbackServer::bind_port(port).is_err(),
            "two listeners bound the same callback port"
        );
    }

    #[test]
    fn the_documented_redirect_uris_match_the_port_list() {
        let uris = documented_redirect_uris();
        assert_eq!(uris.len(), CALLBACK_PORTS.len());
        assert_eq!(uris[0], "http://127.0.0.1:8586/callback");
        for (uri, port) in uris.iter().zip(CALLBACK_PORTS) {
            assert_eq!(port_of(uri), Some(*port), "{uri}");
        }
    }

    #[test]
    fn a_redirect_uri_without_a_port_has_none_to_rebind() {
        assert_eq!(port_of("http://127.0.0.1/callback"), None);
        assert_eq!(port_of("not a url"), None);
    }

    /// Wait for the handler count to reach `want`, up to `budget`.
    ///
    /// Polled rather than slept, so the tests do not depend on machine speed.
    fn await_handlers(server: &CallbackServer, want: usize, budget: Duration) -> usize {
        let deadline = Instant::now() + budget;
        loop {
            let live = server.live_handlers();
            if live == want || Instant::now() >= deadline {
                return live;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// A peer that holds a connection open forever, drip-feeding bytes so
    /// the socket never goes idle but the request line never completes.
    fn trickle(port: u16, stop: &Arc<std::sync::atomic::AtomicBool>) -> Option<TcpStream> {
        use std::io::Write as _;

        let stream = TcpStream::connect((CALLBACK_HOST, port)).ok()?;
        let mut feed = stream.try_clone().ok()?;
        let stop = Arc::clone(stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if feed.write_all(b"x").is_err() || feed.flush().is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        Some(stream)
    }

    /// Send a complete, valid callback request and keep the socket alive
    /// long enough for the answer to be written.
    fn send_callback(port: u16) {
        use std::io::Write as _;

        if let Ok(mut stream) = TcpStream::connect((CALLBACK_HOST, port)) {
            let _ = stream.write_all(
                b"GET /callback?code=real-code&state=state HTTP/1.1\r\n\
                  Host: 127.0.0.1\r\n\r\n",
            );
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(600));
        }
    }

    #[test]
    fn a_saturating_flood_of_trickling_peers_cannot_block_the_redirect() {
        // More peers than MAX_LIVE_HANDLERS, so the over-cap path runs.
        use std::sync::atomic::AtomicBool;

        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");

        let stop = Arc::new(AtomicBool::new(false));
        let held: Vec<TcpStream> = (0..MAX_LIVE_HANDLERS + 16)
            .filter_map(|_| trickle(port, &stop))
            .collect();
        assert!(
            held.len() >= MAX_LIVE_HANDLERS,
            "could not saturate the handler cap: only {} peers connected",
            held.len()
        );

        std::thread::spawn(move || {
            // Well after every slot is occupied.
            std::thread::sleep(Duration::from_millis(900));
            send_callback(port);
        });

        let outcome = server.wait_for_code("state", Duration::from_secs(20), std::io::empty());
        stop.store(true, Ordering::Relaxed);
        drop(held);
        assert_eq!(
            outcome.ok().as_deref(),
            Some("real-code"),
            "a local process saturated the listener and the real callback \
             never got served"
        );
    }

    #[test]
    fn one_peer_cannot_hold_a_handler_slot_beyond_the_request_budget() {
        // The accept loop has to be running, or nothing is ever accepted
        // and the assertion is vacuous.
        use std::sync::atomic::AtomicBool;

        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");
        let stop = Arc::new(AtomicBool::new(false));

        std::thread::scope(|scope| {
            scope.spawn(|| {
                // Long enough to outlive the observation below.
                let _ = server.wait_for_code("state", REQUEST_BUDGET * 4, std::io::empty());
            });

            let held = trickle(port, &stop).expect("local connect");
            assert_eq!(
                await_handlers(&server, 1, Duration::from_secs(2)),
                1,
                "the trickling peer was never accepted, so this test would \
                 prove nothing"
            );

            // The handler must give up despite bytes still arriving. The
            // budget is generous: only the release itself is asserted.
            assert_eq!(
                await_handlers(&server, 0, REQUEST_BUDGET * 3),
                0,
                "a trickling peer is still holding a handler slot long after \
                 the request budget elapsed"
            );

            stop.store(true, Ordering::Relaxed);
            drop(held);
        });
    }

    #[test]
    fn stalled_connections_cannot_starve_the_real_redirect() {
        // Silent peers must not hold up the redirect behind them.
        use std::io::Write as _;
        use std::net::TcpStream;

        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");

        // Hold them open for the whole test: silent, never closed.
        let stalled: Vec<TcpStream> = (0..8)
            .filter_map(|_| TcpStream::connect((CALLBACK_HOST, port)).ok())
            .collect();
        assert_eq!(stalled.len(), 8, "could not set up the stalled peers");

        std::thread::spawn(move || {
            // Arrives after the silent peers are already queued.
            std::thread::sleep(Duration::from_millis(150));
            if let Ok(mut stream) = TcpStream::connect((CALLBACK_HOST, port)) {
                let _ = stream.write_all(
                    b"GET /callback?code=real-code&state=state HTTP/1.1\r\n\
                      Host: 127.0.0.1\r\n\r\n",
                );
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(500));
            }
        });

        // Serving the stalled peers serially would exceed this budget, so
        // success means the redirect was served concurrently.
        let budget = Duration::from_secs(6);
        assert!(
            REQUEST_BUDGET * stalled.len() as u32 > budget,
            "the budget is too generous for this to prove anything"
        );
        let code = server
            .wait_for_code("state", budget, std::io::empty())
            .expect("a silent peer must not starve the real redirect");
        assert_eq!(code, "real-code");
        drop(stalled);
    }

    #[test]
    fn a_stalled_connection_cannot_outlive_the_announced_timeout() {
        // The announced timeout is the real bound: a peer cannot stretch a
        // login.
        use std::net::TcpStream;

        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");

        // Connect and then say nothing at all, holding the socket open.
        let _stalled = TcpStream::connect((CALLBACK_HOST, port)).expect("local connect");

        let budget = Duration::from_millis(300);
        let started = Instant::now();
        let error = server
            .wait_for_code("state", budget, std::io::empty())
            .expect_err("no redirect is coming");
        let elapsed = started.elapsed();

        assert!(
            matches!(error, OAuthError::CallbackTimeout { .. }),
            "expected a timeout, got {error:?}"
        );
        // One silent peer must not add seconds to the wait.
        assert!(
            elapsed < budget + REQUEST_BUDGET,
            "a stalled connection extended the wait to {elapsed:?}, well past \
             its {budget:?} budget"
        );
    }

    #[test]
    fn stray_connections_do_not_consume_the_login() {
        // Only the deadline may end the wait, so after several stray
        // connections the listener is still willing to serve the real
        // redirect.
        use std::io::Write as _;
        use std::net::TcpStream;

        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");

        // Many stray connections first.
        std::thread::spawn(move || {
            for _ in 0..80 {
                if let Ok(stream) = TcpStream::connect((CALLBACK_HOST, port)) {
                    drop(stream);
                }
            }
            // Then the genuine redirect.
            if let Ok(mut stream) = TcpStream::connect((CALLBACK_HOST, port)) {
                let _ = stream.write_all(
                    b"GET /callback?code=real-code&state=state HTTP/1.1\r\n\
                      Host: 127.0.0.1\r\n\r\n",
                );
                let _ = stream.flush();
                // Keep the socket alive long enough to be read.
                std::thread::sleep(Duration::from_millis(400));
            }
        });

        let code = server
            .wait_for_code("state", Duration::from_secs(20), std::io::empty())
            .expect("stray connections must not defeat the real redirect");
        assert_eq!(code, "real-code");
    }

    #[test]
    fn valid_non_callback_requests_do_not_consume_the_login() {
        // Well-formed GETs that are not the callback must be answered and
        // ignored; only the deadline may end the wait.
        use std::io::{Read as _, Write as _};
        use std::net::TcpStream;

        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");

        std::thread::spawn(move || {
            let stray = |path: &str| {
                if let Ok(mut stream) = TcpStream::connect((CALLBACK_HOST, port)) {
                    let _ = stream.write_all(
                        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
                    );
                    let _ = stream.flush();
                    // Read the answer so the exchange completes normally.
                    let mut sink = [0_u8; 64];
                    let _ = stream.read(&mut sink);
                }
            };
            for _ in 0..60 {
                stray("/favicon.ico");
            }
            if let Ok(mut stream) = TcpStream::connect((CALLBACK_HOST, port)) {
                let _ = stream.write_all(
                    b"GET /callback?code=real-code&state=state HTTP/1.1\r\n\
                      Host: 127.0.0.1\r\n\r\n",
                );
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(400));
            }
        });

        let code = server
            .wait_for_code("state", Duration::from_secs(20), std::io::empty())
            .expect("stray GETs must not defeat the real redirect");
        assert_eq!(code, "real-code");
    }

    #[test]
    fn the_wait_is_bounded_by_the_deadline_alone() {
        // The loop ends when the deadline passes, and nothing else.
        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let budget = Duration::from_millis(200);
        let started = Instant::now();
        let error = server
            .wait_for_code("state", budget, std::io::empty())
            .expect_err("no redirect is coming");
        assert!(
            matches!(error, OAuthError::CallbackTimeout { .. }),
            "{error:?}"
        );
        assert!(
            started.elapsed() < budget + REQUEST_BUDGET,
            "the wait overran its budget: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_pasted_address_completes_the_wait_without_the_redirect() {
        // Junk and a stale address first: neither may end the login.
        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let uri = server.redirect_uri().to_string();
        let pasted = format!(
            "\nnot a url\n{uri}?code=old-code&state=stale\n{uri}?code=real-code&state=state\n"
        );
        let code = server
            .wait_for_code(
                "state",
                Duration::from_secs(5),
                std::io::Cursor::new(pasted),
            )
            .expect("the pasted address must complete the login");
        assert_eq!(code, "real-code");
    }

    #[test]
    fn the_redirect_still_wins_when_nothing_useful_is_pasted() {
        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let port = port_of(server.redirect_uri()).expect("a bound port");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            send_callback(port);
        });
        let code = server
            .wait_for_code(
                "state",
                Duration::from_secs(10),
                std::io::Cursor::new("garbage\n"),
            )
            .expect("input that ends early must not end the wait");
        assert_eq!(code, "real-code");
    }

    #[test]
    fn waiting_times_out_without_a_redirect() {
        let server = CallbackServer::bind_ephemeral().expect("loopback bind");
        let error = server
            .wait_for_code("state", Duration::from_millis(120), std::io::empty())
            .expect_err("no browser is coming");
        assert!(
            matches!(error, OAuthError::CallbackTimeout { .. }),
            "expected a timeout, got {error:?}"
        );
        assert!(error.to_string().contains("otl auth login"));
    }
}
