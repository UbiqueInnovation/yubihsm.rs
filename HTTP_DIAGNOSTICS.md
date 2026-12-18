# HTTP response diagnostics

The `feature/http-response-diagnostics` branch carries a transport-only patch on top of the
revision published as yubihsm 0.42.1 (`a88072eb90afd826a677a7273008658cc95dc22c`).

`Connector::take_http_response()` retrieves and clears the most recent HTTP response snapshot,
including after a failed request. Capture is bounded to 8 KiB of headers and 4 KiB of body. Extra
reads of a non-200 response body have a 250 ms budget. Fragmented reads append to the response
buffer. Cryptographic commands and session handling are unchanged.

Each HTTP command opens a fresh TCP connection and sends `Connection: close`. This avoids
reusing a socket closed by the connector's idle timeout while preserving the authenticated HSM
session across commands. Each socket uses `HttpConfig.timeout_ms` for connection establishment,
reads, and writes.

Snapshots may contain sensitive data. The caller must apply redaction and decide when to log them.
The Heidi bridge logs redacted diagnostics only after failed operations and discards successful
response snapshots.
