//! Connections to HTTP servers

use std::{
    fmt::Write as FmtWrite,
    io::Write,
    net::{TcpStream, ToSocketAddrs},
    string::String,
    sync::Mutex,
    time::Duration,
    vec::Vec,
};

use super::{error::Error, path::PathBuf, request, response, HTTP_VERSION, USER_AGENT};

/// Default timeout in milliseconds (20 seconds)
const DEFAULT_TIMEOUT_MS: u64 = 20000;

/// Options when building a `Connection`
pub struct ConnectionOptions {
    timeout: Duration,
}

impl Default for ConnectionOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
        }
    }
}

/// HTTP client for a remote host
pub struct Connection {
    /// Host header to send in HTTP requests
    host: String,

    /// Timeout for each new socket
    timeout: Duration,
    response: Mutex<Option<crate::connector::http::HttpResponse>>,
}

impl Connection {
    /// Create a client for an HTTP server
    pub fn new(addr: &str, port: u16, opts: &ConnectionOptions) -> Self {
        Self {
            host: format!("{addr}:{port}"),
            timeout: opts.timeout,
            response: Mutex::new(None),
        }
    }

    fn connect(&self) -> Result<TcpStream, Error> {
        let socketaddr = &self.host.to_socket_addrs()?.next().ok_or_else(|| {
            err!(
                AddrInvalid,
                "couldn't resolve DNS for {}",
                self.host.split(':').next().unwrap()
            )
        })?;

        let socket = TcpStream::connect_timeout(socketaddr, self.timeout)?;
        socket.set_read_timeout(Some(self.timeout))?;
        socket.set_write_timeout(Some(self.timeout))?;
        Ok(socket)
    }

    pub(crate) fn take_http_response(&self) -> Option<crate::connector::http::HttpResponse> {
        self.response.lock().ok()?.take()
    }

    /// Make an HTTP POST request to the given path
    pub fn post<P: Into<PathBuf>>(
        &self,
        into_path: P,
        body: &request::Body,
    ) -> Result<response::Body, Error> {
        let path = into_path.into();
        let mut headers = String::new();

        writeln!(headers, "POST {path} {HTTP_VERSION}\r")?;
        writeln!(headers, "Host: {}\r", self.host)?;
        writeln!(headers, "User-Agent: {USER_AGENT}\r")?;
        writeln!(headers, "Connection: close\r")?;
        writeln!(headers, "Content-Length: {}\r", body.0.len())?;
        writeln!(headers, "\r")?;

        // Make a Nagle-friendly request by combining headers and body
        let mut request: Vec<u8> = headers.into();
        request.extend_from_slice(body.0.as_slice());

        // The connector can close idle HTTP connections without notice. HSM sessions are
        // independent of TCP sockets, so send each command over a fresh connection.
        let mut last = self.response.lock().unwrap();
        *last = None;
        let mut socket = self.connect()?;
        socket.write_all(&request)?;

        let mut snapshot = crate::connector::http::HttpResponse::default();
        let result = response::Reader::new(&mut &socket, &mut snapshot, |remaining| {
            let _ = socket.set_read_timeout(Some(self.timeout.min(remaining)));
        });
        *last = Some(snapshot);
        Ok(result?.into_body())
    }
}
