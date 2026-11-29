// SPDX-License-Identifier: GPL-3.0-or-later
//! Freezes the Waydroid container while the screen is locked.
//!
//! A running Android keeps the phone out of its deepest idle states often
//! enough to cost ~10 mA, and Waydroid freezes it only when Android suspends
//! itself, which it does not do on a phone screen lock. We follow the Phosh
//! lock screen (org.gnome.ScreenSaver.ActiveChanged on the session bus) and
//! ask the Waydroid container service to freeze the container
//! `FREEZE_DELAY` after locking, and to thaw it on unlock.
//!
//! The bus is watched through `gdbus monitor`, and the container service is
//! called with `gdbus call`, so the bridge needs no D-Bus library.
//! `WAYDROID_FREEZE_ON_LOCK=0` turns this off.

use std::io::{ErrorKind, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

/// Short locks (checking the time) do not freeze Android.
const FREEZE_DELAY: Duration = Duration::from_secs(30);
const RESPAWN_DELAY: Duration = Duration::from_secs(5);
const MAX_LINE: usize = 4096;
/// Exists while the container runs.
const CONTAINER_CGROUP: &str = "/sys/fs/cgroup/lxc.payload.waydroid";

pub struct LockFreezer {
    enabled: bool,
    monitor: Option<(Child, ChildStdout)>,
    buf: Vec<u8>,
    next_spawn: Instant,
    freeze_at: Option<Instant>,
    /// We froze the container and have to thaw it.
    frozen: bool,
}

impl LockFreezer {
    pub fn new() -> Self {
        let enabled = std::env::var("WAYDROID_FREEZE_ON_LOCK").map_or(true, |v| v != "0");
        // A previous instance may have died with the container frozen.
        let freeze = Path::new(CONTAINER_CGROUP).join("cgroup.freeze");
        if enabled && std::fs::read_to_string(freeze).is_ok_and(|s| s.trim() == "1") {
            container_call("Unfreeze");
        }
        LockFreezer {
            enabled,
            monitor: None,
            buf: Vec::new(),
            next_spawn: Instant::now(),
            freeze_at: None,
            frozen: false,
        }
    }

    pub fn fd(&self) -> Option<RawFd> {
        self.monitor.as_ref().map(|(_, out)| out.as_raw_fd())
    }

    pub fn deadline(&self) -> Option<Instant> {
        if !self.enabled {
            return None;
        }
        let spawn = self.monitor.is_none().then_some(self.next_spawn);
        match (spawn, self.freeze_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Spawns the monitor when needed and freezes when the delay is over.
    pub fn tick(&mut self, now: Instant) {
        if !self.enabled {
            return;
        }
        if self.monitor.is_none() && now >= self.next_spawn {
            self.spawn_monitor();
        }
        if self.freeze_at.is_some_and(|t| now >= t) {
            self.freeze_at = None;
            if Path::new(CONTAINER_CGROUP).exists() {
                crate::debug(format_args!("screen locked, freezing Waydroid"));
                container_call("Freeze");
                self.frozen = true;
            }
        }
    }

    pub fn on_readable(&mut self) {
        let Some((_, out)) = &mut self.monitor else { return };
        let mut chunk = [0u8; 1024];
        let eof = loop {
            match out.read(&mut chunk) {
                Ok(0) => break true,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break false,
                Err(_) => break true,
            }
        };
        while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            self.handle_line(&String::from_utf8_lossy(&line));
        }
        if self.buf.len() > MAX_LINE {
            self.buf.clear();
        }
        if eof {
            self.monitor_died();
        }
    }

    fn handle_line(&mut self, line: &str) {
        let Some(rest) = line.split("org.gnome.ScreenSaver.ActiveChanged").nth(1) else {
            return;
        };
        if rest.contains("true") {
            if !self.frozen && self.freeze_at.is_none() {
                self.freeze_at = Some(Instant::now() + FREEZE_DELAY);
            }
        } else if rest.contains("false") {
            self.thaw();
        }
    }

    fn thaw(&mut self) {
        self.freeze_at = None;
        if self.frozen {
            crate::debug(format_args!("screen unlocked, thawing Waydroid"));
            container_call("Unfreeze");
            self.frozen = false;
        }
    }

    fn spawn_monitor(&mut self) {
        let child = Command::new("gdbus")
            .args([
                "monitor",
                "--session",
                "--dest",
                "org.gnome.ScreenSaver",
                "--object-path",
                "/org/gnome/ScreenSaver",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(mut child) => {
                let out = child.stdout.take().expect("piped stdout");
                // SAFETY: fcntl on a pipe fd we own.
                unsafe {
                    let fd = out.as_raw_fd();
                    let flags = libc::fcntl(fd, libc::F_GETFL);
                    libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
                self.monitor = Some((child, out));
            }
            Err(_) => {
                // No gdbus: give up rather than retry forever.
                self.enabled = false;
            }
        }
    }

    fn monitor_died(&mut self) {
        if let Some((mut child, _)) = self.monitor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.buf.clear();
        self.next_spawn = Instant::now() + RESPAWN_DELAY;
        // We no longer know the lock state; leave Android running.
        self.thaw();
    }
}

impl Drop for LockFreezer {
    fn drop(&mut self) {
        if let Some((mut child, _)) = self.monitor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Calls the Waydroid container service; any user may call it.
fn container_call(method: &str) {
    let child = Command::new("gdbus")
        .args([
            "call",
            "--system",
            "--dest",
            "id.waydro.Container",
            "--object-path",
            "/ContainerManager",
            "--method",
        ])
        .arg(format!("id.waydro.ContainerManager.{method}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        // Reap it without blocking the event loop.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}
