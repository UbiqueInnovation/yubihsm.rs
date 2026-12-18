//! HTTP transport to `yubihsm-connector`

use super::{client, config::HttpConfig};
use crate::connector::{self, Connection};
use std::time::Duration;
use uuid::Uuid;

/// Connection to YubiHSM via HTTP requests to `yubihsm-connector`.
///
/// The `yubihsm-connector` service is a small HTTP(S) service which exposes a
/// YubiHSM 2 to a network, allowing several clients using it concurrently.
///
/// This connection communicates with a YubiHSM 2 via `yubihsm-connector`. For
/// more information on `yubihsm-connector`, see:
///
/// <https://developers.yubico.com/YubiHSM2/Component_Reference/yubihsm-connector/>
pub struct HttpConnection {
    /// HTTP connection
    connection: client::Connection,
}

impl HttpConnection {
    /// Create a client for a `yubihsm-connector` service
    pub(crate) fn new(config: &HttpConfig) -> Self {
        let connection = client::Connection::new(
            &config.addr,
            config.port,
            Duration::from_millis(config.timeout_ms),
        );

        HttpConnection { connection }
    }

    /// Make an HTTP POST request to a `yubihsm-connector` service
    pub(super) fn post(
        &self,
        path: &str,
        _uuid: Uuid,
        body: &[u8],
    ) -> Result<Vec<u8>, connector::Error> {
        // TODO: send UUID as `X-Request-ID` header, zero copy body creation
        Ok(self
            .connection
            .post(path, &client::request::Body::new(body))?
            .into_vec())
    }
}

impl Connection for HttpConnection {
    fn take_http_response(&self) -> Option<super::HttpResponse> {
        self.connection.take_http_response()
    }

    /// `POST /connector/api` with a given command message
    fn send_message(
        &self,
        uuid: Uuid,
        cmd: connector::Message,
    ) -> Result<connector::Message, connector::Error> {
        self.post("/connector/api", uuid, cmd.as_ref())
            .map(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::Connector;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        sync::mpsc,
        thread,
        time::Duration,
    };

    fn read_command(socket: &TcpStream) -> Vec<u8> {
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        let mut connection_close = false;
        let mut content_length = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            connection_close |= line.eq_ignore_ascii_case("Connection: close\r\n");
            if let Some(length) = line.strip_prefix("Content-Length: ") {
                content_length = Some(length.trim().parse::<usize>().unwrap());
            }
        }
        assert!(connection_close);
        let mut command = vec![0; content_length.unwrap()];
        reader.read_exact(&mut command).unwrap();
        command
    }

    #[test]
    fn sends_next_command_after_server_closes_previous_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (closed, first_closed) = mpsc::channel();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                assert_eq!(read_command(&socket), [0x06, 0, 0]);
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n\x86\0\0")
                    .unwrap();
                drop(socket);
                let _ = closed.send(());
            }
        });
        let connector = Connector::http(&HttpConfig {
            addr: "127.0.0.1".into(),
            port,
            timeout_ms: 2000,
        });
        let send = || connector.send_message(Uuid::default(), vec![0x06, 0, 0].into());
        assert_eq!(send().unwrap().as_ref(), &[0x86, 0, 0]);
        first_closed.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(send().unwrap().as_ref(), &[0x86, 0, 0]);
        server.join().unwrap();
    }

    #[test]
    fn configured_http_timeout_applies_to_response_reads() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            assert_eq!(read_command(&socket), [0x06, 0, 0]);
            thread::sleep(Duration::from_millis(800));
            // The client should already have timed out and closed its socket.
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n\x86\0\0");
        });
        let connector = Connector::http(&HttpConfig {
            addr: "127.0.0.1".into(),
            port,
            timeout_ms: 100,
        });
        let started = std::time::Instant::now();
        let result = connector.send_message(Uuid::default(), vec![0x06, 0, 0].into());
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_millis(600));
        server.join().unwrap();
    }

    #[cfg(all(feature = "mockhsm", feature = "passwords"))]
    #[test]
    fn retains_authenticated_session_across_separate_http_connections() {
        use crate::{Client, Credentials};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let hsm = Connector::mockhsm();
            // CreateSession, AuthenticateSession and two encrypted Echo commands.
            for expected in [0x03, 0x04, 0x05, 0x05] {
                let (mut socket, _) = listener.accept().unwrap();
                let command = read_command(&socket);
                assert_eq!(command[0], expected);
                let response = hsm.send_message(Uuid::default(), command.into()).unwrap();
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    response.as_ref().len()
                )
                .unwrap();
                socket.write_all(response.as_ref()).unwrap();
            }
        });
        let connector = Connector::http(&HttpConfig {
            addr: "127.0.0.1".into(),
            port,
            timeout_ms: 2000,
        });
        let client =
            Client::open(connector, Credentials::from_password(1, b"password"), false).unwrap();
        let session_id = client.session().unwrap().id();
        assert!(client.ping().is_ok());
        assert!(client.ping().is_ok());
        assert_eq!(client.session().unwrap().id(), session_id);
        server.join().unwrap();
    }
}
