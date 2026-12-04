use super::*;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener},
    thread,
};

const REDIRECT: &str = "http://127.0.0.1:56789";
const CONFIG: &str = r#"{
    "installed": {
        "client_id": "fixture.apps.googleusercontent.com",
        "client_secret": "desktop-client-fixture",
        "auth_uri": "https://ignored.invalid/authorize",
        "token_uri": "https://ignored.invalid/token"
    }
}"#;

fn config() -> ClientConfig {
    serde_json::from_value(
        serde_json::from_str::<serde_json::Value>(CONFIG).unwrap()["installed"].clone(),
    )
    .unwrap()
}

#[test]
fn accepts_installed_config_and_uses_google_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("google-client.json");
    fs::write(&path, CONFIG).unwrap();
    let config = ClientConfig::read(&path).unwrap();
    let grant = Authorization::new(&config, REDIRECT);
    assert_eq!(grant.url.host_str(), Some("accounts.google.com"));
    assert_eq!(grant.url.path(), "/o/oauth2/v2/auth");
    let pairs: HashMap<_, _> = grant.url.query_pairs().into_owned().collect();
    assert_eq!(pairs["client_id"], config.client_id);
    assert_eq!(pairs["redirect_uri"], REDIRECT);
    assert_eq!(pairs["response_type"], "code");
    assert_eq!(pairs["scope"], format!("{SCOPE} {PERSONAL_SCOPE}"));
    assert_eq!(pairs["access_type"], "offline");
    assert_eq!(pairs["prompt"], "consent");
    assert_eq!(pairs["state"], grant.state);
    assert_eq!(pairs["code_challenge_method"], "S256");
    assert_eq!(pairs["code_challenge"], pkce_challenge(&grant.verifier));
    assert!((43..=128).contains(&grant.verifier.len()));
    assert_ne!(grant.verifier, grant.state);
    assert_ne!(grant.state, Authorization::new(&config, REDIRECT).state);
    assert!(!grant.url.as_str().contains("desktop-client-fixture"));
    assert!(!grant.url.as_str().contains(&grant.verifier));

    fs::write(&path, CONFIG.replace("installed", "web")).unwrap();
    assert!(ClientConfig::read(&path).is_err());
}

#[test]
fn pkce_matches_the_rfc_7636_test_vector() {
    assert_eq!(
        pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
}

struct Request {
    line: String,
    form: HashMap<String, String>,
}

fn fixture(status: &'static str, body: &'static str) -> (Google, thread::JoinHandle<Request>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut content_length = 0;
        loop {
            let mut header = String::new();
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
        }
        let mut form = vec![0; content_length];
        reader.read_exact(&mut form).unwrap();
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ).unwrap();
        Request {
            line: request_line.trim().into(),
            form: url::form_urlencoded::parse(&form).into_owned().collect(),
        }
    });
    (
        Google::with_endpoints(format!("{base}/token"), format!("{base}/revoke")).unwrap(),
        server,
    )
}

#[test]
fn exchanges_code_using_form_and_receives_offline_credentials() {
    let (google, server) = fixture(
        "200 OK",
        r#"{"access_token":"access-fixture","expires_in":3600,"token_type":"Bearer","refresh_token":"refresh-fixture","scope":"https://www.googleapis.com/auth/drive.readonly https://www.googleapis.com/auth/drive"}"#,
    );
    let (access, refresh) = google
        .exchange(&config(), REDIRECT, "fixture/code+", "verifier")
        .unwrap()
        .into_tokens(true)
        .unwrap();
    let request = server.join().unwrap();
    assert_eq!(request.line, "POST /token HTTP/1.1");
    assert_eq!(request.form["grant_type"], "authorization_code");
    assert_eq!(
        request.form["client_id"],
        "fixture.apps.googleusercontent.com"
    );
    assert_eq!(request.form["client_secret"], "desktop-client-fixture");
    assert_eq!(request.form["code"], "fixture/code+");
    assert_eq!(request.form["code_verifier"], "verifier");
    assert_eq!(request.form["redirect_uri"], REDIRECT);
    assert_eq!(access.value, "access-fixture");
    assert!(access.is_fresh());
    assert_eq!(refresh.as_deref(), Some("refresh-fixture"));
}

#[test]
fn refresh_and_revocation_send_secrets_in_the_body() {
    let (google, server) = fixture(
        "200 OK",
        r#"{"access_token":"new-access-fixture","expires_in":3600,"token_type":"Bearer"}"#,
    );
    let (access, refresh) = google
        .refresh(&config(), "refresh-fixture")
        .unwrap()
        .into_tokens(false)
        .unwrap();
    let request = server.join().unwrap();
    assert_eq!(request.line, "POST /token HTTP/1.1");
    assert_eq!(request.form["grant_type"], "refresh_token");
    assert_eq!(request.form["refresh_token"], "refresh-fixture");
    assert_eq!(access.value, "new-access-fixture");
    assert!(refresh.is_none());

    let (google, server) = fixture("400 Bad Request", r#"{"error":"invalid_token"}"#);
    google.revoke("refresh-fixture").unwrap();
    let request = server.join().unwrap();
    assert_eq!(request.line, "POST /revoke HTTP/1.1");
    assert_eq!(request.form["token"], "refresh-fixture");
}

#[test]
fn classifies_oauth_errors_without_returning_google_response_details() {
    let (google, server) = fixture(
        "400 Bad Request",
        r#"{"error":"invalid_grant","error_description":"sensitive-fixture"}"#,
    );
    let result = google.refresh(&config(), "refresh-fixture");
    server.join().unwrap();
    assert!(matches!(result, Err(TokenError::InvalidGrant)));
    assert!(!TokenError::InvalidGrant.message().contains("fixture"));
}

const READ_ONLY_RESPONSE: &str = r#"{"access_token":"fixture","expires_in":3600,"token_type":"Bearer","refresh_token":"refresh-fixture","scope":"https://www.googleapis.com/auth/drive.readonly"}"#;

#[test]
fn authorization_code_requires_explicit_full_drive_scope() {
    let missing_scope = r#"{"access_token":"fixture","expires_in":3600,"token_type":"Bearer","refresh_token":"refresh-fixture"}"#;
    for body in [missing_scope, READ_ONLY_RESPONSE] {
        let (google, server) = fixture("200 OK", body);
        let response = google
            .exchange(&config(), REDIRECT, "fixture-code", "verifier")
            .unwrap();
        server.join().unwrap();
        assert!(matches!(
            response.into_tokens(true),
            Err(TokenError::MissingScope)
        ));
    }
}

#[test]
fn refresh_rejects_explicit_read_only_scope() {
    let (google, server) = fixture("200 OK", READ_ONLY_RESPONSE);
    let response = google.refresh(&config(), "refresh-fixture").unwrap();
    server.join().unwrap();
    assert!(matches!(
        response.into_tokens(false),
        Err(TokenError::MissingScope)
    ));
}
