//! The update feed's server on 127.0.0.1.

use super::{Bench, PORT};
use agent_screen_tests::sleep_ms;
use anyhow::Result;
use std::process::{Child, Command, Stdio};

/// Serves a folder, and takes about 4 s to send a DMG.
const SLOW: &str = r#"
import http.server, sys, time
class Slow(http.server.SimpleHTTPRequestHandler):
    def copyfile(self, source, out):
        data = source.read()
        parts = 40 if self.path.endswith(".dmg") else 1
        size = len(data) // parts + 1
        for start in range(0, len(data), size):
            out.write(data[start:start + size])
            out.flush()
            time.sleep(0.1 if parts > 1 else 0)
    def log_message(self, *args):
        pass
handler = lambda *args: Slow(*args, directory=sys.argv[2])
http.server.ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), handler).serve_forever()
"#;

/// The feed's server, gone once dropped.
pub(crate) struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

impl Bench {
    pub(crate) fn serve(&self) -> Result<Server> {
        self.python(&["-m", "http.server", PORT, "--bind", "127.0.0.1", "-d"])
    }

    pub(crate) fn serve_slowly(&self) -> Result<Server> {
        self.python(&["-c", SLOW, PORT])
    }

    /// A server that takes the feed's folder as its last argument.
    fn python(&self, args: &[&str]) -> Result<Server> {
        let server = Command::new("/usr/bin/python3")
            .args(args)
            .arg(self.dir.join("feed"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        sleep_ms(1000);
        Ok(Server(server))
    }
}
