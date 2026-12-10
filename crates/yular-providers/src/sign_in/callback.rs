//! The shared loopback callback reader. Wrong attempts never consume a login.

use reqwest::Url;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;

/// How long one connection to the listener may take to send its request.
/// Keeps a stray connection that sends nothing from blocking the real one.
const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest request head the listener reads. The callback's query string
/// is a few hundred bytes; this leaves plenty of room.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

/// How many connections the listener reads from at the same time. Each one
/// is read in its own task, so that a slow or silent client cannot hold up
/// the browser; the limit keeps a flood of connections from using up the
/// process's file handles.
const MAX_PENDING_CONNECTIONS: usize = 32;

/// The plain-text pages the browser shows after coming back to yular.
///
/// They are passed in by the caller so that all user-facing text lives in
/// one place (the command line's `text` module).
#[derive(Debug, Clone)]
pub struct BrowserPages {
    /// Shown when the sign-in succeeded.
    pub success: String,
    /// Shown when it did not; the terminal says why.
    pub failure: String,
    /// Shown for a request to the callback address that does not carry
    /// this attempt's `state`. Such a request is ignored, and the sign-in
    /// keeps waiting for the real one.
    pub wrong_attempt: String,
}

/// Accepts connections until one is a request for the callback path with
/// this attempt's `state`, and returns it with its query parameters.
///
/// Anything else is answered and ignored, and the listener keeps waiting:
/// a browser asking for `/favicon.ico` gets a 404, and a callback with
/// another `state` (or none) gets the `wrong_attempt` page. Any local
/// process or web page can send requests to this address, so none of them
/// may end the sign-in; only the overall timeout does. Checking `state`
/// here, before the request counts as the callback, prevents a stray or
/// hostile request from consuming another sign-in attempt.
pub(crate) async fn wait_for_callback(
    listener: &TcpListener,
    callback_path: &str,
    state: &str,
    pages: &BrowserPages,
) -> Result<(TcpStream, Vec<(String, String)>), std::io::Error> {
    // Requests are read in separate tasks, so a client that connects and
    // sends nothing cannot keep the real callback waiting. Dropping the set
    // when this function returns stops the tasks still running.
    let mut reading = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if reading.len() < MAX_PENDING_CONNECTIONS => {
                let (connection, _) =
                    accepted?;
                reading.spawn(read_request(connection));
            }
            // `join_next` gives `None` when no read is running; the branch
            // is then skipped and only `accept` is waited for.
            Some(read) = reading.join_next() => {
                // A read that timed out, failed or was not a `GET` (`None`),
                // or a task that panicked (`Err`), is simply dropped.
                let Ok(Some((mut connection, target))) = read else {
                    continue;
                };
                // The target is a path with a query; a base makes it a full
                // URL that `Url` can split into parts and decode.
                let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
                    continue;
                };
                if url.path() != callback_path {
                    let _ = respond(&mut connection, "404 Not Found", "Not found").await;
                    continue;
                }
                let query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
                let returned_state = query
                    .iter()
                    .find(|(key, _)| key == "state")
                    .map(|(_, value)| value.as_str());
                if returned_state != Some(state) {
                    let _ = respond(&mut connection, "400 Bad Request", &pages.wrong_attempt).await;
                    continue;
                }
                return Ok((connection, query));
            }
        }
    }
}

/// Reads one connection's request, giving up after [`REQUEST_READ_TIMEOUT`].
/// Returns the connection, to answer on, with the request's target.
async fn read_request(mut connection: TcpStream) -> Option<(TcpStream, String)> {
    let target = tokio::time::timeout(REQUEST_READ_TIMEOUT, request_target(&mut connection))
        .await
        .ok()??;
    Some((connection, target))
}

/// Reads an HTTP request's head and returns the target of a `GET`, such as
/// `/auth/callback?code=...`. Returns `None` for anything else.
///
/// Parsing this much HTTP by hand avoids a web server dependency: the
/// listener only ever needs the first line of one request.
async fn request_target(connection: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = connection.read(&mut chunk).await.ok()?;
        if read == 0 || head.len() > MAX_REQUEST_BYTES {
            break;
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&head);
    let mut parts = head.lines().next()?.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    (method == "GET" && target.starts_with('/')).then(|| target.to_owned())
}

/// Sends a minimal plain-text HTTP response and closes the connection.
pub(crate) async fn respond(
    connection: &mut TcpStream,
    status: &str,
    body: &str,
) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    connection.write_all(response.as_bytes()).await?;
    connection.shutdown().await
}

/// Listeners for a redirect that advertises `localhost`: reserve both
/// loopback families so a browser cannot deliver a code to another server.
/// omp registry/oauth/callback-server.ts:533-598 uses this binding policy.
pub(crate) struct LocalhostListeners {
    ipv4: TcpListener,
    ipv6: Option<TcpListener>,
    port: u16,
}

impl LocalhostListeners {
    /// Prefer the registered port; only address collisions select another.
    pub(crate) async fn bind(preferred_port: u16) -> std::io::Result<Self> {
        match Self::bind_pair(preferred_port).await {
            Ok(listeners) => return Ok(listeners),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(error) => return Err(error),
        }
        // omp permits four redraws if an ephemeral IPv4 port is occupied on
        // IPv6. Every failed pair drops its IPv4 listener before retrying.
        for attempt in 0..=4 {
            match Self::bind_pair(0).await {
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && attempt < 4 => {}
                result => return result,
            }
        }
        unreachable!("the final bind attempt always returns")
    }

    async fn bind_pair(port: u16) -> std::io::Result<Self> {
        let ipv4 = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let port = ipv4.local_addr()?.port();
        let ipv6 = match TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, port)).await {
            Ok(listener) => Some(listener),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => return Err(error),
            // As in omp, a host without a usable IPv6 loopback keeps IPv4.
            Err(_) => None,
        };
        Ok(Self { ipv4, ipv6, port })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) async fn wait(
        &self,
        path: &str,
        state: &str,
        pages: &BrowserPages,
    ) -> std::io::Result<(TcpStream, Vec<(String, String)>)> {
        let ipv6 = async {
            match &self.ipv6 {
                Some(listener) => wait_for_callback(listener, path, state, pages).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            result = wait_for_callback(&self.ipv4, path, state, pages) => result,
            result = ipv6 => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn localhost_reserves_the_preferred_port_on_both_available_families() {
        let listeners = LocalhostListeners::bind(0).await.unwrap();
        let port = listeners.port();
        assert!(TcpListener::bind(("127.0.0.1", port)).await.is_err());
        if listeners.ipv6.is_some() {
            assert!(TcpListener::bind(("::1", port)).await.is_err());
        }
        drop(listeners);
        let listeners = LocalhostListeners::bind(port).await.unwrap();
        assert_eq!(listeners.port(), port);
    }

    #[tokio::test]
    async fn a_collision_on_either_family_selects_another_port() {
        let occupied = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = occupied.local_addr().unwrap().port();
        assert_ne!(LocalhostListeners::bind(port).await.unwrap().port(), port);
        if let Ok(occupied) = TcpListener::bind(("::1", 0)).await {
            let port = occupied.local_addr().unwrap().port();
            assert_ne!(LocalhostListeners::bind(port).await.unwrap().port(), port);
        }
    }

    #[tokio::test]
    async fn either_loopback_family_can_deliver_the_callback() {
        for ipv6 in [false, true] {
            let listeners = LocalhostListeners::bind(0).await.unwrap();
            if ipv6 && listeners.ipv6.is_none() {
                continue;
            }
            let host = if ipv6 { "[::1]" } else { "127.0.0.1" };
            let url = format!(
                "http://{host}:{}/callback?state=expected&code=code",
                listeners.port()
            );
            let waiting = tokio::spawn(async move {
                let pages = BrowserPages {
                    success: "ok".into(),
                    failure: "failure".into(),
                    wrong_attempt: "wrong".into(),
                };
                let (mut connection, query) = listeners
                    .wait("/callback", "expected", &pages)
                    .await
                    .unwrap();
                respond(&mut connection, "200 OK", "ok").await.unwrap();
                query
            });
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(url)
                .send()
                .await
                .unwrap();
            assert_eq!(response.text().await.unwrap(), "ok");
            assert!(
                waiting
                    .await
                    .unwrap()
                    .contains(&("code".into(), "code".into()))
            );
        }
    }
}
