//! A daemon's life after its last pane, with a real Neovim (ADR 0003): it
//! outlives its pane with unsaved changes, listing them, until an attach or
//! a save.

use super::*;
use std::sync::{Arc, Mutex};

/// A launcher's terminal, attached by hand: a pty whose output is kept as
/// it comes, and the helper's end of its socket.
struct Launcher {
    stream: Option<UnixStream>,
    screen: Arc<Mutex<Vec<u8>>>,
}

impl Launcher {
    /// Attaches a new 80 x 24 pty to the daemon at `address`.
    fn attach(address: &Address) -> Result<Launcher> {
        let (master, slave) = crate::daemon::surface::open_pty(80, 24);
        let screen = Arc::new(Mutex::new(Vec::new()));
        let shown = Arc::clone(&screen);
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                // SAFETY: `buf` is valid for its length.
                let n = unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) };
                if n <= 0 {
                    break;
                }
                shown.lock().unwrap().extend_from_slice(&buf[..n as usize]);
            }
            // SAFETY: closing the pty's master.
            unsafe { libc::close(master) };
        });
        let stream = fake_launcher_ready(address, slave)?;
        Ok(Launcher {
            stream: Some(stream),
            screen,
        })
    }

    /// Waits up to 10 s for its terminal to show `text`.
    fn until_shows(&self, text: &str) -> bool {
        within_10s(|| {
            let screen = self.screen.lock().unwrap();
            screen.windows(text.len()).any(|w| w == text.as_bytes())
        })
    }

    /// Its terminal goes, as closing its Rex pane does.
    fn hang_up(&mut self) {
        self.stream = None;
    }
}

/// Runs a daemon in `dir` over Neovim with `args`, its first pane a
/// launcher's, while `drive` runs on a thread of its own, given that
/// launcher. Returns how the daemon ended and what `drive` returned.
fn driven<T: Send + 'static>(
    dir: &Claimed,
    args: &[&str],
    drive: impl FnOnce(Launcher) -> T + Send + 'static,
) -> (Result<()>, T) {
    let address = dir.address();
    let mut drive = Some(drive);
    let mut driver = None;
    let result = serve(
        dir,
        args,
        Config {
            nvim_command: &["nvim", "--clean", "-n"],
            ready: Box::new(|| {
                let launcher = Launcher::attach(&address)?;
                let drive = drive.take().unwrap();
                driver = Some(std::thread::spawn(move || drive(launcher)));
                Ok(())
            }),
            ..Config::new()
        },
    );
    let driven = driver.unwrap().join().unwrap();
    (result, driven)
}

/// A file for test `tag` holding `text`, as Neovim names it: macOS's `/var`
/// is `/private/var`.
fn file_with(tag: &str, text: &str) -> String {
    let file = temp_file(tag);
    fs::write(&file, text).unwrap();
    fs::canonicalize(&file)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// Waits up to 10 s for `done`.
fn within_10s(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Quits the Neovim listening at its socket as it drops, unless disarmed:
/// a driver that fails mustn't leave its daemon unattached for good.
struct QuitOnDrop(Option<std::path::PathBuf>);

impl Drop for QuitOnDrop {
    fn drop(&mut self) {
        if let Some(sock) = self.0.take()
            && let Ok(stream) = UnixStream::connect(&sock)
        {
            let mut nvim = crate::nvim::nvim::for_test_on(stream);
            nvim.request("nvim_command", 1);
            msgpack::write_str(nvim.writer(), "qa!");
            let _ = nvim.flush();
        }
    }
}

/// The current window of the Neovim listening at `sock`.
fn current_win_at(sock: &std::path::Path) -> i64 {
    let mut nvim = crate::nvim::nvim::for_test_on(UnixStream::connect(sock).unwrap());
    let id = nvim.request("nvim_get_current_win", 0);
    nvim.flush().unwrap();
    let frame = crate::nvim::nvim::wait_response(&mut nvim, id);
    let rpc::Message::Response { mut result, .. } = frame.message().unwrap() else {
        unreachable!()
    };
    rpc::expect_handle(&mut result).unwrap()
}

/// Runs Ex command `cmd` in the Neovim listening at `sock`.
fn command_at(sock: &std::path::Path, cmd: &str) {
    let mut nvim = crate::nvim::nvim::for_test_on(UnixStream::connect(sock).unwrap());
    let id = nvim.request("nvim_command", 1);
    msgpack::write_str(nvim.writer(), cmd);
    nvim.flush().unwrap();
    crate::nvim::nvim::wait_response(&mut nvim, id);
}

#[test]
fn with_unsaved_changes_the_daemon_outlives_its_last_pane_until_they_are_saved() {
    if !have_nvim() {
        return;
    }
    let (_base, dir) = test_dir();
    let file = file_with("changed", "text\n");
    let unsaved = dir.unsaved_path();
    let nvim_sock = dir.nvim_sock();
    let address = dir.address();
    let args = [file.as_str(), "-c", "normal! ichanged"];
    let file_in = file.clone();
    let (result, said) = driven(&dir, &args, move |mut l| {
        let mut quit = QuitOnDrop(Some(nvim_sock.clone()));
        let mut said = vec![l.until_shows("changedtext")];
        let window = current_win_at(&nvim_sock);
        l.hang_up();
        // it stays, listing the file
        let listed = format!("unsaved 1\n{file_in}\n");
        said.push(within_10s(|| {
            fs::read_to_string(&unsaved).ok() == Some(listed.clone())
        }));
        // an attach takes the window it kept, and the list goes
        let mut again = Launcher::attach(&address).unwrap();
        said.push(again.until_shows("changedtext"));
        said.push(current_win_at(&nvim_sock) == window);
        said.push(within_10s(|| !exists(&unsaved)));
        // unattached again; saved, it ends
        again.hang_up();
        said.push(within_10s(|| exists(&unsaved)));
        command_at(&nvim_sock, "wall");
        quit.0 = None;
        said
    });
    let saved = fs::read_to_string(&file);
    let _ = fs::remove_file(&file);
    assert_eq!(vec![true; 6], said);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!("changedtext\n", saved.unwrap());
    assert!(!exists(dir.unsaved_path()));
}
