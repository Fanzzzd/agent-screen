//! Where the app's control endpoint lives, per platform: a Unix domain
//! socket on macOS and Linux, a named pipe on Windows. Only the user who
//! runs the app can open it.

use tokio::io::{AsyncRead, AsyncWrite};

pub type Reader = Box<dyn AsyncRead + Unpin + Send>;
pub type Writer = Box<dyn AsyncWrite + Unpin + Send>;

/// A second app beside the user's, for tests: `AGENTSCREEN_INSTANCE=e2e`
/// gives it its own socket and display serials. Letters, digits and dashes.
/// A development build is the `dev` instance unless told otherwise, so it
/// never answers for the user's installed Agent Screen.
pub fn instance() -> Option<String> {
    std::env::var("AGENTSCREEN_INSTANCE")
        .ok()
        .filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .or_else(|| is_dev_build().then(|| "dev".to_string()))
}

/// The bundle `scripts/bundle.sh` builds for development, beside the
/// release one: its own name and bundle id, so macOS keeps its privacy
/// grants and agents keep their registration apart.
const DEV_BUNDLE: &str = "Agent Screen Dev.app";

/// Whether this process runs from the development bundle.
pub fn is_dev_build() -> bool {
    std::env::current_exe().is_ok_and(|exe| is_dev_exe(&exe))
}

pub fn is_dev_exe(exe: &std::path::Path) -> bool {
    exe.components().any(|c| c.as_os_str() == DEV_BUNDLE)
}

/// The per-user directory where the app keeps its control socket, web
/// preview state file and its store (ADR 0035).
pub fn state_dir() -> std::path::PathBuf {
    let home = dirs::home_dir().unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        dirs::data_dir()
            .unwrap_or_else(|| home.join("Library/Application Support"))
            .join("Agent Screen")
    }
    // XDG_RUNTIME_DIR is per user and mode 0700 by the spec.
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(|dir| std::path::PathBuf::from(dir).join("agent-screen"))
            .unwrap_or_else(|| home.join(".local/state/agent-screen"))
    }
    #[cfg(windows)]
    {
        dirs::data_local_dir()
            .unwrap_or_else(|| home.join("AppData/Local"))
            .join("Agent Screen")
    }
}

/// The socket, in a directory only the user can read.
#[cfg(unix)]
pub fn socket_path() -> std::path::PathBuf {
    let base = state_dir();
    match instance() {
        Some(instance) => base.join(format!("control-{instance}.sock")),
        None => base.join("control.sock"),
    }
}

/// Where the app records the port of its loopback web preview server, named
/// per instance like `socket_path`.
pub fn web_state_path() -> std::path::PathBuf {
    web_state_path_for(&state_dir(), instance().as_deref())
}

fn web_state_path_for(base: &std::path::Path, instance: Option<&str>) -> std::path::PathBuf {
    match instance {
        Some(instance) => base.join(format!("web-{instance}.json")),
        None => base.join("web.json"),
    }
}

/// Sanitize a Windows username into a safe named-pipe suffix segment.
#[cfg(any(windows, test))]
fn pipe_name_for(user: &str, instance: Option<&str>) -> String {
    let clean: String = user
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let user = if clean.is_empty() { "user" } else { &clean };
    match instance {
        Some(instance) => format!(r"\\.\pipe\agent-screen-control-{user}-{instance}"),
        None => format!(r"\\.\pipe\agent-screen-control-{user}"),
    }
}

/// The pipe, named per user. The app creates it with a security
/// descriptor that admits only that user.
#[cfg(windows)]
pub fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    pipe_name_for(&user, instance().as_deref())
}

#[cfg(any(windows, test))]
pub(crate) const ERROR_PIPE_BUSY: i32 = 231;

#[cfg(any(windows, test))]
pub(crate) fn is_pipe_busy(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_PIPE_BUSY)
}

pub async fn connect() -> std::io::Result<(Reader, Writer)> {
    #[cfg(unix)]
    {
        let stream = tokio::net::UnixStream::connect(socket_path()).await?;
        let (reader, writer) = stream.into_split();
        Ok((Box::new(reader), Box::new(writer)))
    }
    #[cfg(windows)]
    {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        connect_until(deadline).await
    }
}

/// Connect to the app's Windows named pipe, retrying `ERROR_PIPE_BUSY` until
/// `deadline` without exceeding it.
#[cfg(windows)]
pub(crate) async fn connect_until(
    deadline: tokio::time::Instant,
) -> std::io::Result<(Reader, Writer)> {
    connect_named_pipe(&pipe_name(), deadline).await
}

/// Connect to a Windows named pipe, retrying briefly when all server instances
/// are momentarily busy accepting another client (`ERROR_PIPE_BUSY`).
#[cfg(windows)]
async fn connect_named_pipe(
    name: &str,
    deadline: tokio::time::Instant,
) -> std::io::Result<(Reader, Writer)> {
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(name) {
            Ok(pipe) => {
                let (reader, writer) = tokio::io::split(pipe);
                return Ok((Box::new(reader), Box::new(writer)));
            }
            Err(error) if is_pipe_busy(&error) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(error);
                }
                let sleep = std::time::Duration::from_millis(20).min(deadline - now);
                tokio::time::sleep(sleep).await;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn web_state_path_names_instance_like_control_socket() {
        let base = Path::new("/tmp/agent-screen-state");
        assert_eq!(
            web_state_path_for(base, None),
            Path::new("/tmp/agent-screen-state/web.json")
        );
        assert_eq!(
            web_state_path_for(base, Some("e2e")),
            Path::new("/tmp/agent-screen-state/web-e2e.json")
        );
    }

    #[test]
    fn pipe_name_sanitizes_user_and_appends_instance() {
        assert_eq!(
            pipe_name_for("Klaus.fan", None),
            r"\\.\pipe\agent-screen-control-Klaus.fan"
        );
        assert_eq!(
            pipe_name_for("Jane Doe", Some("e2e")),
            r"\\.\pipe\agent-screen-control-Jane_Doe-e2e"
        );
        assert_eq!(
            pipe_name_for("", None),
            r"\\.\pipe\agent-screen-control-user"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn named_pipe_connect_retries_when_server_is_momentarily_busy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::ServerOptions;

        let name = pipe_name_for("test", Some(&format!("busy-{}", std::process::id())));
        let first = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        // Occupy the only open server instance so the second client hits ERROR_PIPE_BUSY.
        let holder = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&name)
            .unwrap();
        first.connect().await.unwrap();
        let server_name = name.clone();
        let server = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            let next = ServerOptions::new().create(&server_name).unwrap();
            drop(holder);
            drop(first);
            next.connect().await.unwrap();
            let (mut r, mut w) = tokio::io::split(next);
            let mut buf = [0u8; 4];
            r.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            w.write_all(b"pong").await.unwrap();
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let (mut r, mut w) = connect_named_pipe(&name, deadline).await.unwrap();
        w.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        r.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");
        server.await.unwrap();
    }
}
