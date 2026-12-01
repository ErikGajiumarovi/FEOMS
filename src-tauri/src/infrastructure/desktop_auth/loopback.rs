use std::{
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use url::form_urlencoded;

const LISTEN_ERROR: &str = "Не удалось открыть локальный канал подключения к Google Диску.";
const TIMEOUT: &str = "Время ожидания подтверждения истекло. Подключите Google Диск снова.";
const MAX_HEADERS: usize = 8192;

pub(super) struct Callback {
    listener: TcpListener,
    host: String,
}

enum Grant {
    Code(String),
    Denied,
}

impl Callback {
    pub(super) fn bind() -> Result<Self, &'static str> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| LISTEN_ERROR)?;
        listener.set_nonblocking(true).map_err(|_| LISTEN_ERROR)?;
        let host = listener.local_addr().map_err(|_| LISTEN_ERROR)?.to_string();
        Ok(Self { listener, host })
    }

    pub(super) fn redirect_uri(&self) -> String {
        format!("http://{}", self.host)
    }

    pub(super) fn wait(
        &self,
        expected_state: &str,
        cancelled: &AtomicBool,
    ) -> Result<String, &'static str> {
        self.wait_until(
            expected_state,
            cancelled,
            Instant::now() + Duration::from_secs(180),
        )
    }

    fn wait_until(
        &self,
        expected_state: &str,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<String, &'static str> {
        while Instant::now() < deadline {
            if cancelled.load(Ordering::Acquire) {
                return Err(super::CANCELLED);
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let request_deadline = deadline.min(Instant::now() + Duration::from_secs(2));
                    let grant = read_headers(&mut stream, request_deadline)
                        .and_then(|headers| parse_callback(&headers, &self.host, expected_state));
                    respond(&mut stream, grant.is_some());
                    match grant {
                        Some(Grant::Code(code)) => return Ok(code),
                        Some(Grant::Denied) => return Err(super::CANCELLED),
                        None => {}
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25))
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return Err(LISTEN_ERROR),
            }
        }
        Err(TIMEOUT)
    }
}

fn read_headers(stream: &mut TcpStream, deadline: Instant) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    let mut headers = Vec::with_capacity(1024);
    let mut buffer = [0; 1024];
    while headers.len() < MAX_HEADERS {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        stream.set_read_timeout(Some(remaining)).ok()?;
        let available = buffer.len().min(MAX_HEADERS - headers.len());
        let read = stream.read(&mut buffer[..available]).ok()?;
        if read == 0 {
            return None;
        }
        headers.extend_from_slice(&buffer[..read]);
        if let Some(end) = headers.windows(4).position(|window| window == b"\r\n\r\n") {
            headers.truncate(end);
            return String::from_utf8(headers).ok();
        }
    }
    None
}

fn parse_callback(headers: &str, host: &str, expected_state: &str) -> Option<Grant> {
    let mut lines = headers.split("\r\n");
    let mut request = lines.next()?.split_ascii_whitespace();
    let ("GET", target, "HTTP/1.1") = (request.next()?, request.next()?, request.next()?) else {
        return None;
    };
    let mut hosts = lines.filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("host").then_some(value.trim())
    });
    if request.next().is_some() || hosts.next()? != host || hosts.next().is_some() {
        return None;
    }
    let ("/", query) = target.split_once('?')? else {
        return None;
    };

    let (mut state, mut code, mut error) = (None, None, None);
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        let field = match key.as_ref() {
            "state" => &mut state,
            "code" => &mut code,
            "error" => &mut error,
            _ => continue,
        };
        if value.is_empty() || field.replace(value).is_some() {
            return None;
        }
    }

    if !bool::from(state?.as_bytes().ct_eq(expected_state.as_bytes())) {
        return None;
    }
    match (code, error) {
        (Some(code), None) => Some(Grant::Code(code.into_owned())),
        (None, Some(_)) => Some(Grant::Denied),
        _ => None,
    }
}

fn respond(stream: &mut TcpStream, accepted: bool) {
    const DONE: &str = "<!doctype html><html lang=ru><meta charset=utf-8><title>FEOMS</title><p>Вернитесь в FEOMS, чтобы проверить результат подключения.</p><script>history.replaceState(null,'','/')</script>";
    const INVALID: &str = "<!doctype html><html lang=ru><meta charset=utf-8><title>FEOMS</title><p>Запрос подключения не распознан.</p>";
    let (status, body) = if accepted {
        ("200 OK", DONE)
    } else {
        ("400 Bad Request", INVALID)
    };
    // Only this static page may run script. It removes the authorization code from the address bar.
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'sha256-/pjm5mjVC8qSf3E2vn/Jvti9PA65a7Nkc8TYEuKfhyQ='; frame-ancestors 'none'; base-uri 'none'\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visit(host: &str, path: &str) -> String {
        let mut browser = TcpStream::connect(host).unwrap();
        browser
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(browser, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
        let mut response = String::new();
        browser.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn accepts_only_matching_state_and_never_echoes_the_code() {
        let callback = Callback::bind().unwrap();
        assert!(callback.redirect_uri().starts_with("http://127.0.0.1:"));
        let host = callback.host.clone();
        let browser = thread::spawn(move || {
            assert!(visit(&host, "/?state=wrong&code=wrong-code").starts_with("HTTP/1.1 400"));
            assert!(
                visit(&host, "/?state=nonce&state=nonce&code=duplicate-state")
                    .starts_with("HTTP/1.1 400")
            );
            let response = visit(&host, "/?code=fixture%2Fcode%2B&scope=ignored&state=nonce");
            assert!(response.starts_with("HTTP/1.1 200"));
            assert!(response.contains("Cache-Control: no-store"));
            assert!(!response.contains("fixture"));
            assert!(!response.contains("nonce"));
        });
        let result = callback.wait_until(
            "nonce",
            &AtomicBool::new(false),
            Instant::now() + Duration::from_secs(3),
        );
        browser.join().unwrap();
        assert_eq!(result, Ok("fixture/code+".into()));
    }

    #[test]
    fn accepts_denial_only_from_the_configured_host() {
        let host = "127.0.0.1:8080";
        assert!(parse_callback(
            "GET /?state=nonce&error=access_denied HTTP/1.1\r\nHost: example.test:8080",
            host,
            "nonce"
        )
        .is_none());
        assert!(matches!(
            parse_callback(
                "GET /?state=nonce&error=access_denied HTTP/1.1\r\nHost: 127.0.0.1:8080",
                host,
                "nonce"
            ),
            Some(Grant::Denied)
        ));
    }

    #[test]
    fn finishes_on_cancellation_and_timeout() {
        let callback = Callback::bind().unwrap();
        assert_eq!(
            callback.wait_until(
                "nonce",
                &AtomicBool::new(true),
                Instant::now() + Duration::from_secs(1)
            ),
            Err(super::super::CANCELLED)
        );
        assert_eq!(
            callback.wait_until("nonce", &AtomicBool::new(false), Instant::now()),
            Err(TIMEOUT)
        );
    }
}
