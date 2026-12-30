//! Client for the persistent Blood policy process (JSON-lines protocol v1).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug)]
pub struct PolicyError {
    pub message: String,
    pub retryable: bool,
}

impl PolicyError {
    fn new(msg: impl Into<String>, retryable: bool) -> Self {
        PolicyError { message: msg.into(), retryable }
    }
    pub fn unavailable(&self) -> bool {
        !self.retryable
    }
}

pub struct PolicyClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub path: String,
    pub restarts: u32,
    pub requests: u64,
}

impl PolicyClient {
    /// Spawns the Blood policy binary (already built by `make build`) and performs the
    /// version handshake. The child stays alive until `shutdown`.
    pub fn spawn(path: &str) -> Result<Self, PolicyError> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| PolicyError::new(format!("spawn {path}: {e}"), true))?;
        let stdin = child.stdin.take().ok_or_else(|| PolicyError::new("no stdin pipe", true))?;
        let stdout = child.stdout.take().ok_or_else(|| PolicyError::new("no stdout pipe", true))?;
        let mut c = PolicyClient {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            path: path.to_string(),
            restarts: 0,
            requests: 0,
        };
        let hello = c.request(r#"{"v":1,"op":"ping"}"#)?;
        if !hello.contains("\"ok\":true") {
            return Err(PolicyError::new(format!("policy handshake failed: {hello}"), false));
        }
        Ok(c)
    }

    /// One request/response round trip. Returns the raw JSON response line.
    pub fn request(&mut self, line: &str) -> Result<String, PolicyError> {
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| PolicyError::new(format!("policy write: {e}"), true))?;
        let mut buf = String::new();
        let n = self
            .stdout
            .read_line(&mut buf)
            .map_err(|e| PolicyError::new(format!("policy read: {e}"), true))?;
        self.requests += 1;
        if n == 0 {
            return Err(PolicyError::new("policy process closed stdout", true));
        }
        Ok(buf.trim_end().to_string())
    }

    pub fn alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => true,
            _ => false,
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.stdin.write_all(b"{\"v\":1,\"op\":\"shutdown\"}\n");
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }
}

impl Drop for PolicyClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
