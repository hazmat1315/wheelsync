//! The real binary without a window: what scripts and display-less machines rely on.

use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::process::{Command, Stdio};

fn wheelsync() -> Command {
    Command::new(env!("CARGO_BIN_EXE_wheelsync"))
}

#[test]
fn version_is_printed() {
    let out = wheelsync().arg("--version").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        text.trim(),
        concat!("wheelsync ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn headless_serves_the_link_and_logs_to_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = wheelsync()
        .args(["--headless", "--no-audio", "--no-mdns"])
        .args(["--bind", "127.0.0.1", "--port", "0"])
        .arg("--data-dir")
        .arg(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut log = String::new();
    let addr = loop {
        let start = log.len();
        assert_ne!(stdout.read_line(&mut log).unwrap(), 0, "it exited:\n{log}");
        if let Some(addr) = log[start..].strip_prefix("WHEELSYNC_LINK ws://") {
            break addr.trim().to_owned();
        }
    };
    assert!(log.contains("audio: silent null output"), "{log}");
    TcpStream::connect(addr).unwrap();

    #[cfg(unix)]
    {
        // Ctrl-C ends it cleanly.
        let pid = child.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-INT", &pid])
                .status()
                .unwrap()
                .success()
        );
        stdout.read_to_string(&mut log).unwrap();
        assert!(child.wait().unwrap().success());
        assert!(log.contains("bye"), "{log}");
    }
    #[cfg(not(unix))]
    {
        child.kill().unwrap();
        child.wait().unwrap();
        stdout.read_to_string(&mut log).unwrap();
    }
}
