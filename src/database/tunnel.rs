//! A database connection's SSH tunnel: the system's `ssh` in local port
//! forward mode (`-N -T -L 127.0.0.1:<local>:<db host>:<db port>`), with the
//! password or key passphrase handed over through askpass (never argv or a
//! file). There's no ControlMaster: the child is killed when the connection
//! closes or fails to open.

use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    process::{Child, ChildStderr, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{ConnectionConfig, SshAuth, backend::CONNECT_TIMEOUT};

/// What of ssh's errors is kept for reporting.
const MAX_STDERR: usize = 16 * 1024;

/// The pieces of the `ssh` command line, separated from spawning so tests can
/// check the arguments and environment without an ssh binary.
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub remove_env: Vec<String>,
}

/// The live tunnel: its ssh child and the local port the database driver
/// connects to. Dropping it kills ssh and waits for it.
pub struct Tunnel {
    child: Child,
    local_port: u16,
    stderr: Option<std::thread::JoinHandle<()>>,
}

impl Tunnel {
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
    }
}

/// Opens a tunnel for `config`. `secret` is the SSH password (Password auth)
/// or key passphrase (Key auth); None makes ssh run with BatchMode=yes.
pub fn open(config: &ConnectionConfig, secret: Option<&str>) -> Result<Tunnel, String> {
    let program = std::env::var("KUANA_SSH").ok().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| "ssh".to_string());
    let exe = std::env::current_exe().map_err(|e| format!("SSH tunnel failed: couldn't find the Kuana executable: {e}"))?;
    let exe = exe.to_string_lossy().into_owned();
    let local_port = free_port()?;
    let spec = build_command(&program, &exe, config, local_port, secret)?;
    let mut command = Command::new(&spec.program);
    command.args(&spec.args);
    for key in &spec.remove_env {
        command.env_remove(key);
    }
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("SSH tunnel failed: couldn't start {}: {e}", spec.program))?;
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("SSH tunnel failed: no error pipe from ssh".into());
    };
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let drain = {
        let buffer = buffer.clone();
        std::thread::Builder::new().name("ssh-stderr".into()).spawn(move || drain_stderr(stderr, buffer))
    };
    let drain = match drain {
        Ok(drain) => drain,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("SSH tunnel failed: {err}"));
        }
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, local_port));
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stderr = collected_stderr(&buffer, Some(drain));
                return Err(failure(&format!("failed ({status})"), &stderr));
            }
            Ok(None) => {}
            Err(err) => {
                stop(child, Some(drain));
                let stderr = collected_stderr(&buffer, None);
                return Err(failure(&format!("failed: {err}"), &stderr));
            }
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            return Ok(Tunnel { child, local_port, stderr: Some(drain) });
        }
        if Instant::now() >= deadline {
            stop(child, Some(drain));
            let stderr = collected_stderr(&buffer, None);
            return Err(failure("timed out", &stderr));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The `ssh` arguments and environment for one tunnel (pure; tests use it).
pub fn build_command(program: &str, exe: &str, config: &ConnectionConfig, local_port: u16, secret: Option<&str>) -> Result<CommandSpec, String> {
    let Some(ssh) = &config.ssh else {
        return Err("SSH tunnel failed: no SSH settings".into());
    };
    let ssh_host = ssh.host.trim();
    let user = ssh.user.trim();
    if ssh_host.is_empty() {
        return Err("SSH tunnel failed: enter the SSH host".into());
    }
    if ssh_host.starts_with('-') || ssh_host.chars().any(char::is_whitespace) {
        return Err("SSH tunnel failed: the SSH host isn't a valid host name".into());
    }
    if user.is_empty() || user.chars().any(char::is_whitespace) {
        return Err("SSH tunnel failed: enter the SSH user name".into());
    }
    let db_host = config.host.trim();
    let db_port = if config.port == 0 { config.kind.default_port() } else { config.port };
    if db_host.is_empty() || db_host.chars().any(char::is_whitespace) {
        return Err("SSH tunnel failed: enter the database host".into());
    }
    let db_host = if db_host.contains(':') && !db_host.starts_with('[') { format!("[{db_host}]") } else { db_host.to_string() };
    let mut args = vec![
        "-N".to_string(),
        "-T".to_string(),
        "-L".to_string(),
        format!("127.0.0.1:{local_port}:{db_host}:{db_port}"),
        "-p".to_string(),
        ssh.port().to_string(),
        "-l".to_string(),
        user.to_string(),
    ];
    match &ssh.auth {
        SshAuth::Password => {
            args.push("-o".into());
            args.push("PreferredAuthentications=password,keyboard-interactive".into());
        }
        SshAuth::Key { path } => {
            let path = path.to_string_lossy();
            if path.trim().is_empty() {
                return Err("SSH tunnel failed: choose the private key file".into());
            }
            let expanded = crate::clone_dialog::expand_home(path.trim());
            args.push("-i".into());
            args.push(expanded.to_string_lossy().into_owned());
            args.push("-o".into());
            args.push("PreferredAuthentications=publickey".into());
        }
    }
    for option in [
        "ExitOnForwardFailure=yes",
        "ConnectTimeout=15",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        "StrictHostKeyChecking=accept-new",
        "LogLevel=ERROR",
        "ControlMaster=no",
        "ControlPath=none",
        "NumberOfPasswordPrompts=1",
    ] {
        args.push("-o".into());
        args.push(option.into());
    }
    if secret.is_none() {
        args.push("-o".into());
        args.push("BatchMode=yes".into());
    }
    args.push(ssh_host.to_string());
    let mut env = Vec::new();
    let mut remove_env = vec!["KUANA_ASKPASS".to_string()];
    if let Some(secret) = secret {
        let display = std::env::var("DISPLAY").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| ":0".into());
        env.push(("SSH_ASKPASS".into(), exe.to_string()));
        env.push(("SSH_ASKPASS_REQUIRE".into(), "force".into()));
        env.push(("DISPLAY".into(), display));
        env.push(("KUANA_ASKPASS_PASSWORD".into(), secret.to_string()));
    } else {
        remove_env.extend(["SSH_ASKPASS".into(), "SSH_ASKPASS_REQUIRE".into(), "KUANA_ASKPASS_PASSWORD".into()]);
    }
    Ok(CommandSpec { program: program.to_string(), args, env, remove_env })
}

fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("SSH tunnel failed: couldn't find a local port: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("SSH tunnel failed: couldn't find a local port: {e}"))?.port();
    drop(listener);
    Ok(port)
}

fn drain_stderr(mut stderr: ChildStderr, buffer: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 1024];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut buffer = buffer.lock().unwrap_or_else(|e| e.into_inner());
                if buffer.len() < MAX_STDERR {
                    let take = (MAX_STDERR - buffer.len()).min(n);
                    buffer.extend_from_slice(&chunk[..take]);
                }
            }
        }
    }
}

fn stop(mut child: Child, stderr: Option<std::thread::JoinHandle<()>>) {
    let _ = child.kill();
    let _ = child.wait();
    if let Some(stderr) = stderr {
        let _ = stderr.join();
    }
}

fn collected_stderr(buffer: &Arc<Mutex<Vec<u8>>>, stderr: Option<std::thread::JoinHandle<()>>) -> String {
    if let Some(stderr) = stderr {
        let _ = stderr.join();
    }
    let bytes = buffer.lock().unwrap_or_else(|e| e.into_inner()).clone();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

fn failure(what: &str, stderr: &str) -> String {
    if stderr.is_empty() {
        format!("SSH tunnel {what}")
    } else {
        format!("SSH tunnel {what}: {stderr}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{ConnectionConfig, DbKind, SshAuth, SshTunnel};
    use std::path::PathBuf;

    fn config(auth: SshAuth) -> ConnectionConfig {
        ConnectionConfig {
            kind: DbKind::Postgres,
            host: "db.internal".into(),
            port: 5433,
            ssh: Some(SshTunnel { host: "bastion.example.com".into(), port: 2222, user: "alice".into(), auth, save_secret: true }),
            ..Default::default()
        }
    }

    #[test]
    fn password_auth_uses_askpass_and_never_argv_for_the_secret() {
        let cfg = config(SshAuth::Password);
        let spec = build_command("ssh", "/Applications/Kuana.app/Contents/MacOS/kuana", &cfg, 45678, Some("s3cret")).unwrap();
        assert_eq!(spec.program, "ssh");
        assert_eq!(
            spec.args,
            [
                "-N", "-T", "-L", "127.0.0.1:45678:db.internal:5433", "-p", "2222", "-l", "alice",
                "-o", "PreferredAuthentications=password,keyboard-interactive",
                "-o", "ExitOnForwardFailure=yes",
                "-o", "ConnectTimeout=15",
                "-o", "ServerAliveInterval=15",
                "-o", "ServerAliveCountMax=3",
                "-o", "StrictHostKeyChecking=accept-new",
                "-o", "LogLevel=ERROR",
                "-o", "ControlMaster=no",
                "-o", "ControlPath=none",
                "-o", "NumberOfPasswordPrompts=1",
                "bastion.example.com",
            ]
        );
        assert!(!spec.args.iter().any(|a| a.contains("s3cret")));
        assert!(!spec.args.iter().any(|a| a == "BatchMode=yes"));
        let env = |key: &str| spec.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(env("SSH_ASKPASS"), Some("/Applications/Kuana.app/Contents/MacOS/kuana"));
        assert_eq!(env("SSH_ASKPASS_REQUIRE"), Some("force"));
        assert_eq!(env("KUANA_ASKPASS_PASSWORD"), Some("s3cret"));
        assert!(env("DISPLAY").is_some_and(|d| !d.is_empty()));
    }

    #[test]
    fn key_auth_expands_tilde_and_uses_batch_mode_without_a_passphrase() {
        let cfg = config(SshAuth::Key { path: PathBuf::from("~/.ssh/id_ed25519") });
        let spec = build_command("ssh", "/bin/kuana", &cfg, 4321, None).unwrap();
        let at = spec.args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(spec.args[at + 1], crate::clone_dialog::expand_home("~/.ssh/id_ed25519").to_string_lossy());
        assert!(spec.args.windows(2).any(|w| w[0] == "-o" && w[1] == "PreferredAuthentications=publickey"));
        assert!(spec.args.windows(2).any(|w| w[0] == "-o" && w[1] == "BatchMode=yes"));
        assert!(spec.env.is_empty());
        assert!(spec.remove_env.iter().any(|k| k == "SSH_ASKPASS"));
        assert!(!spec.args.iter().any(|a| a.contains("s3cret")));
    }

    #[test]
    fn key_passphrase_uses_askpass_without_batch_mode() {
        let cfg = config(SshAuth::Key { path: PathBuf::from("/keys/id_rsa") });
        let spec = build_command("ssh", "/bin/kuana", &cfg, 4321, Some("pass phrase")).unwrap();
        assert!(spec.args.windows(2).any(|w| w[0] == "-i" && w[1] == "/keys/id_rsa"));
        assert!(!spec.args.windows(2).any(|w| w[0] == "-o" && w[1] == "BatchMode=yes"));
        assert!(spec.env.iter().any(|(k, v)| k == "KUANA_ASKPASS_PASSWORD" && v == "pass phrase"));
        assert!(!spec.args.iter().any(|a| a.contains("pass phrase")));
    }

    #[test]
    fn missing_or_invalid_fields_are_rejected() {
        let mut cfg = config(SshAuth::Password);
        cfg.ssh.as_mut().unwrap().host = String::new();
        assert!(build_command("ssh", "exe", &cfg, 1, Some("x")).err().unwrap().contains("SSH host"));
        cfg.ssh.as_mut().unwrap().host = "-oProxyCommand=bad".into();
        assert!(build_command("ssh", "exe", &cfg, 1, Some("x")).is_err());
        cfg.ssh.as_mut().unwrap().host = "host".into();
        cfg.ssh.as_mut().unwrap().user = String::new();
        assert!(build_command("ssh", "exe", &cfg, 1, Some("x")).is_err());
        let mut cfg = config(SshAuth::Key { path: PathBuf::new() });
        cfg.ssh.as_mut().unwrap().host = "host".into();
        assert!(build_command("ssh", "exe", &cfg, 1, None).err().unwrap().contains("private key"));
    }

    #[test]
    fn default_ssh_port_is_22() {
        let mut tunnel = SshTunnel::default();
        assert_eq!(tunnel.port(), 22);
        tunnel.port = 0;
        assert_eq!(tunnel.port(), 22);
        tunnel.port = 2022;
        assert_eq!(tunnel.port(), 2022);
    }
}
