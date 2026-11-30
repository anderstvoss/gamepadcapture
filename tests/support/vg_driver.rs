use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;

pub const WAIT: Duration = Duration::from_secs(10);
pub const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Deserialize)]
pub struct Node {
    pub event_node: PathBuf,
    pub sysfs_path: PathBuf,
}

impl Node {
    pub fn assert_removed(&self) {
        let deadline = Instant::now() + WAIT;
        while self.sysfs_path.exists() && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
        assert!(!self.sysfs_path.exists(), "test pad remained in sysfs");
    }
}

pub struct Driver(Child);

impl Driver {
    pub fn start() -> (Self, Node) {
        let binary = env::var_os("GC_VG_DRIVER")
            .filter(|path| !path.is_empty())
            .expect("set GC_VG_DRIVER to the built tools/vg-driver binary");
        let child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the vg-driver executable");
        let mut driver = Self(child);
        let stdout = driver.0.stdout.take().expect("vg-driver stdout pipe");
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut line = String::new();
            let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
            let _ = sender.send(result);
        });
        let line = receiver
            .recv_timeout(WAIT)
            .expect("vg-driver must announce its event node within the startup timeout")
            .expect("read the vg-driver announcement");
        if line.is_empty() {
            let (status, stderr) = driver.finish();
            panic!("vg-driver exited before announcing a pad ({status}): {stderr}");
        }
        let node: Node = serde_json::from_str(&line).expect("valid vg-driver announcement");
        assert_eq!(node.event_node.parent(), Some(Path::new("/dev/input")));
        assert!(node.sysfs_path.starts_with("/sys/devices/virtual/input"));
        (driver, node)
    }

    pub fn send(&mut self, script: &str) {
        let input = self.0.stdin.as_mut().expect("vg-driver stdin pipe");
        writeln!(input, "{script}").expect("send the vg-driver script");
        input.flush().expect("flush the vg-driver script");
    }

    pub fn finish(mut self) -> (ExitStatus, String) {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(status) = self.0.try_wait().expect("wait for vg-driver") {
                break status;
            }
            assert!(Instant::now() < deadline, "vg-driver did not exit in time");
            thread::sleep(POLL_INTERVAL);
        };
        let mut stderr = String::new();
        self.0
            .stderr
            .take()
            .expect("vg-driver stderr pipe")
            .read_to_string(&mut stderr)
            .expect("read vg-driver stderr");
        (status, stderr)
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
