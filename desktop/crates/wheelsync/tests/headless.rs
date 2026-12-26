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

/// `--record-practice` records from the engine until Ctrl-C, then hands the session to
/// the Mix Coach: here it is shorter than the 2-minute minimum, so it is reported and
/// dropped (row and files). The kept/analysed path is covered in `wheelsync-coach`.
#[cfg(unix)]
#[test]
fn headless_practice_recording_stops_on_ctrl_c_and_drops_short_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = wheelsync()
        .args(["--headless", "--no-audio", "--no-link", "--record-practice"])
        .arg("--data-dir")
        .arg(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut log = String::new();
    let session_dir = loop {
        let start = log.len();
        assert_ne!(stdout.read_line(&mut log).unwrap(), 0, "it exited:\n{log}");
        if let Some(d) = log[start..].strip_prefix("WHEELSYNC_COACH_RECORDING ") {
            break std::path::PathBuf::from(d.trim());
        }
    };
    assert!(
        session_dir.starts_with(dir.path().join("sessions")),
        "{log}"
    );
    // Recording: the WAV exists while it runs.
    let wav = session_dir.join("mix.wav");
    let t = std::time::Instant::now();
    while !wav.is_file() && t.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(wav.is_file(), "{log}");
    std::thread::sleep(std::time::Duration::from_millis(500));
    let pid = child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .unwrap()
            .success()
    );
    stdout.read_to_string(&mut log).unwrap();
    assert!(child.wait().unwrap().success(), "{log}");
    assert!(log.contains("WHEELSYNC_COACH Recording was 0:0"), "{log}");
    assert!(log.contains("under 2 min isn't kept"), "{log}");
    assert!(!session_dir.exists(), "short session left behind");
    assert!(log.contains("bye"), "{log}");
}
