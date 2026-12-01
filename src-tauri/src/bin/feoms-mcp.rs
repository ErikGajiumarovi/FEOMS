#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[path = "../presentation/discovery.rs"]
mod discovery;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[path = "../presentation/mcp.rs"]
mod mcp;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod bridge {
    use super::{discovery, mcp};
    use reqwest::{blocking::Client, redirect::Policy, StatusCode};
    use serde_json::Value;
    use std::{
        env,
        io::{self, BufRead, Read, Write},
        path::Path,
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::Duration,
    };

    pub fn run() -> io::Result<()> {
        let default_dir = || dirs::data_local_dir().map(|dir| dir.join("app.feoms.player"));
        #[cfg(windows)]
        let dir = default_dir();
        #[cfg(not(windows))]
        let dir = env::var_os("FEOMS_DATA_DIR")
            .map(std::path::PathBuf::from)
            .or_else(default_dir);
        let dir = dir
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| io::Error::other("FEOMS needs an absolute data directory"))?;
        let timeout = match env::var("FEOMS_MCP_TIMEOUT_SECS") {
            Ok(value) => value
                .parse::<u64>()
                .ok()
                .filter(|value| *value > 0 && *value <= 86400)
                .ok_or_else(|| {
                    io::Error::other("FEOMS_MCP_TIMEOUT_SECS must be between 1 and 86400")
                })?,
            Err(env::VarError::NotPresent) => 3600,
            Err(error) => return Err(io::Error::other(error)),
        };
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(timeout))
            .build()
            .map_err(io::Error::other)?;
        let active = AtomicUsize::new(0);
        let mut input = io::stdin().lock();
        let mut version = None::<String>;
        let mut initialized = false;
        thread::scope(|scope| -> io::Result<()> {
            while let Some(line) = read_frame(&mut input)? {
                let message = match line {
                    Frame::Data(bytes) => mcp::parse(&bytes),
                    Frame::TooLarge => {
                        Err(mcp::error(Value::Null, -32600, "MCP frame exceeds 64 KiB"))
                    }
                };
                let message = match message {
                    Ok(value) => value,
                    Err(response) => {
                        write_response(&response)?;
                        continue;
                    }
                };
                if message["method"] == "initialize" {
                    if version.is_some() {
                        if let Some(id) = message.get("id") {
                            write_response(&mcp::error(
                                id.clone(),
                                -32600,
                                "Server is already initialized",
                            ))?;
                        }
                        continue;
                    }
                    if let Some(response) =
                        mcp::dispatch(message, mcp::LATEST, true, |_| unreachable!())
                    {
                        version = response["result"]["protocolVersion"]
                            .as_str()
                            .map(str::to_owned);
                        write_response(&response)?;
                    }
                    continue;
                }
                let protocol = version.as_deref().unwrap_or(mcp::LATEST);
                if is_initialized_notification(&message) {
                    initialized = version.is_some();
                    continue;
                }
                if protocol == mcp::MARCH
                    && message.as_array().is_some_and(|batch| {
                        batch.iter().any(is_initialized_notification)
                            && !batch.iter().any(|item| item["method"] == "initialize")
                    })
                {
                    initialized = true;
                }

                let permit = initialized.then(|| try_acquire(&active)).flatten();
                if let Some(permit) = permit {
                    let protocol = protocol.to_owned();
                    let client = &client;
                    let dir = &dir;
                    scope.spawn(move || {
                        let _permit = permit;
                        if let Some(response) = mcp::dispatch(message, &protocol, true, |value| {
                            execute(client, dir, value)
                        }) {
                            if let Err(error) = write_response(&response) {
                                eprintln!("FEOMS MCP: {error}");
                            }
                        }
                    });
                } else {
                    let reason = if initialized {
                        "Too many active commands"
                    } else {
                        "Initialize the MCP connection first"
                    };
                    if let Some(response) =
                        mcp::dispatch(message, protocol, true, |_| Err(reason.into()))
                    {
                        write_response(&response)?;
                    }
                }
            }
            Ok(())
        })
    }

    fn is_initialized_notification(message: &Value) -> bool {
        message["jsonrpc"] == "2.0"
            && message["method"] == "notifications/initialized"
            && message.get("id").is_none()
            && message.get("result").is_none()
            && message.get("error").is_none()
            && message.get("params").is_none_or(Value::is_object)
    }

    struct Permit<'a>(&'a AtomicUsize);

    impl Drop for Permit<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn try_acquire(active: &AtomicUsize) -> Option<Permit<'_>> {
        active
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < mcp::MAX_ACTIVE).then_some(n + 1)
            })
            .ok()?;
        Some(Permit(active))
    }

    enum Frame {
        Data(Vec<u8>),
        TooLarge,
    }

    fn read_frame(input: &mut impl BufRead) -> io::Result<Option<Frame>> {
        let mut bytes = Vec::new();
        let count = input
            .take((mcp::MAX_FRAME + 1) as u64)
            .read_until(b'\n', &mut bytes)?;
        if count == 0 {
            return Ok(None);
        }
        if count > mcp::MAX_FRAME && bytes.last() != Some(&b'\n') {
            input.skip_until(b'\n')?;
            return Ok(Some(Frame::TooLarge));
        }
        Ok(Some(Frame::Data(bytes)))
    }

    fn write_response(response: &Value) -> io::Result<()> {
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, response)?;
        out.write_all(b"\n")?;
        out.flush()
    }

    fn execute(client: &Client, dir: &Path, command: Value) -> Result<Value, String> {
        let discovery = discovery::read(dir).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => "Open FEOMS on this device to run this command.",
            _ => "FEOMS agent discovery is unreadable or invalid. Restart FEOMS.",
        })?;
        let response = client
            .post(&discovery.url)
            .header(reqwest::header::ACCEPT, mcp::ACCEPT)
            .bearer_auth(&discovery.token)
            .json(&command)
            .send()
            .map_err(|err| {
                if err.is_connect() {
                    "Cannot connect to the FEOMS app. Open FEOMS and try again."
                } else {
                    "The FEOMS response was lost. Check the app state before retrying this command."
                }
            })?;
        match response.status() {
            StatusCode::OK => response.json().map_err(|_| {
                "FEOMS returned an unreadable result. Check the app state before retrying.".into()
            }),
            StatusCode::BAD_REQUEST => response
                .json::<Value>()
                .ok()
                .and_then(|value| {
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .map_or_else(|| Err("FEOMS rejected the command".into()), Err),
            StatusCode::UNAUTHORIZED => {
                Err("The FEOMS connection changed. Try the command again.".into())
            }
            StatusCode::SERVICE_UNAVAILABLE => Err("FEOMS is busy. Try again.".into()),
            _ => Err(
                "The FEOMS command outcome is unknown. Check the app state before retrying.".into(),
            ),
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn main() -> std::process::ExitCode {
    match bridge::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("FEOMS MCP: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn main() {}
