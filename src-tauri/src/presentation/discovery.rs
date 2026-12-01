use serde::{Deserialize, Serialize};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    net::SocketAddrV4,
    path::Path,
};

const DISCOVERY_LIMIT: u64 = 4096;

#[derive(Deserialize, Serialize)]
pub struct Discovery {
    pub url: String,
    pub token: String,
    #[serde(default)]
    pub mcp_url: Option<String>,
}

pub fn read(dir: &Path) -> io::Result<Discovery> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(dir.join("agent.json"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > DISCOVERY_LIMIT {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid returns the current process identity without taking pointers.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(invalid());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            // FILE_ATTRIBUTE_REPARSE_POINT
            return Err(invalid());
        }
    }
    let mut bytes = Vec::new();
    file.take(DISCOVERY_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > DISCOVERY_LIMIT {
        return Err(invalid());
    }
    let discovery: Discovery = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let command_host = endpoint(&discovery.url, "/command").ok_or_else(invalid)?;
    if discovery
        .mcp_url
        .as_deref()
        .is_some_and(|url| endpoint(url, "/mcp") != Some(command_host))
        || discovery.token.len() != 32
        || !discovery.token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    Ok(discovery)
}

fn endpoint(url: &str, path: &str) -> Option<SocketAddrV4> {
    let authority = url.strip_prefix("http://")?.strip_suffix(path)?;
    let socket: SocketAddrV4 = authority.parse().ok()?;
    if socket.ip() != &std::net::Ipv4Addr::LOCALHOST
        || socket.port() == 0
        || socket.to_string() != authority
    {
        return None;
    }
    Some(socket)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Invalid FEOMS agent discovery file",
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn reads_only_private_discovery_with_literal_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.json");
        let mut discovery = Discovery {
            url: "http://127.0.0.1:32/command".into(),
            token: "a".repeat(32),
            mcp_url: Some("http://127.0.0.1:32/mcp".into()),
        };
        let write =
            |data: &Discovery| std::fs::write(&path, serde_json::to_vec(data).unwrap()).unwrap();
        write(&discovery);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read(dir.path()).is_ok());
        for url in [
            "http://localhost:32/command",
            "http://127.0.0.1:32/command?x=/command",
            "http://127.0.0.1:32@outside/command",
        ] {
            discovery.url = url.into();
            write(&discovery);
            assert!(read(dir.path()).is_err());
        }
        discovery.url = "http://127.0.0.1:32/command".into();
        write(&discovery);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(dir.path()).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let moved = dir.path().join("elsewhere");
        std::fs::rename(&path, &moved).unwrap();
        symlink(moved, path).unwrap();
        assert!(read(dir.path()).is_err());
    }
}
