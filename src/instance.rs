// One Jot per user. The first Jot listens on a local port the OS picked; a Jot started later (double click,
// "Open with") hands its files to it and exits, so two windows never fight over the same swap files.
//
// <config>/instance holds "port token" of the running Jot. A new Jot connects to that port, sends the token
// (so only programs that can read the user's own folder are heard), then one absolute path per line, and
// waits for "ok". When nobody answers, the file is stale (the Jot crashed or was closed) and this Jot becomes
// the server. To decide that for only ONE of several Jots started at the same moment, the check and the
// takeover happen under <config>/instance.lock, a file that only one process can create at a time.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

const ENTRY_FILE: &str = "instance";
const LOCK_FILE: &str = "instance.lock";
const MAX_MESSAGE: u64 = 1 << 20;   // bytes a client may send
const GIVE_UP: Duration = Duration::from_secs(3);
const STALE_LOCK: Duration = Duration::from_secs(10);   // the lock is held for milliseconds; older ones were left by a crash

pub enum Claim {
	Server(TcpListener, String),   // this is the first Jot: listen with `serve`
	Forwarded,                     // the files went to the first Jot: exit
	Alone,                         // the first Jot could not be reached: run on your own
}

// removes the lock file when dropped
struct Lock(PathBuf);

impl Drop for Lock {
	fn drop(&mut self) {
		let _ = std::fs::remove_file(&self.0);
	}
}

// None: someone else holds it (or the folder cannot be written)
fn lock(config: &Path) -> Option<Lock> {
	let path = config.join(LOCK_FILE);
	for _ in 0..2 {
		match OpenOptions::new().write(true).create_new(true).open(&path) {
			Ok(_) => return Some(Lock(path)),
			Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
				let age = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
				if age.is_some_and(|a| a > STALE_LOCK) {
					let _ = std::fs::remove_file(&path);      // left behind by a Jot that died holding it: try again
				} else {
					return None;
				}
			}
			Err(_) => return None,
		}
	}
	None
}

// Becomes the server, or hands `files` to the Jot that already is one.
pub fn claim(config: &Path, files: &[PathBuf]) -> Claim {
	if std::fs::create_dir_all(config).is_err() {
		return Claim::Alone;
	}
	let start = Instant::now();
	while start.elapsed() < GIVE_UP {
		let entry = read_entry(config);
		if entry.as_ref().is_some_and(|(port, token)| send(*port, token, files)) {
			return Claim::Forwarded;
		}
		let Some(_lock) = lock(config) else {
			std::thread::sleep(Duration::from_millis(50));      // another Jot is taking over: look again in a moment
			continue;
		};
		// it may have finished while we waited for the lock
		let now = read_entry(config);
		if now != entry && now.as_ref().is_some_and(|(port, token)| send(*port, token, files)) {
			return Claim::Forwarded;
		}
		return match become_server(config) {
			Some((listener, token)) => Claim::Server(listener, token),
			None => Claim::Alone,
		};
	}
	Claim::Alone
}

// 128 random bits. ponytail: RandomState is seeded from the OS, so no rand crate for this.
fn new_token() -> String {
	use std::hash::{BuildHasher, Hasher};
	(0..2).map(|_| format!("{:016x}", std::collections::hash_map::RandomState::new().build_hasher().finish())).collect()
}

fn become_server(config: &Path) -> Option<(TcpListener, String)> {
	let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;      // port 0: the OS picks a free one
	let port = listener.local_addr().ok()?.port();
	let token = new_token();
	let mut o = OpenOptions::new();
	o.write(true).create(true).truncate(true);
	#[cfg(unix)]
	std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);   // others on the machine must not read it
	o.open(config.join(ENTRY_FILE)).and_then(|mut f| f.write_all(format!("{port} {token}").as_bytes())).ok()?;
	Some((listener, token))
}

fn read_entry(config: &Path) -> Option<(u16, String)> {
	let text = std::fs::read_to_string(config.join(ENTRY_FILE)).ok()?;
	let (port, token) = text.trim().split_once(' ')?;
	Some((port.parse().ok()?, token.to_owned()))
}

// true when the Jot behind the port said "ok"
fn send(port: u16, token: &str, files: &[PathBuf]) -> bool {
	let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
	let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else { return false };
	let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
	let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
	let mut msg = format!("{token}\n");
	for f in files {
		let f = f.to_string_lossy();
		if !f.contains('\n') {      // ponytail: a file name with a line break in it is not sent
			msg += &f;
			msg.push('\n');
		}
	}
	if s.write_all(msg.as_bytes()).is_err() || s.shutdown(Shutdown::Write).is_err() {
		return false;
	}
	let mut ack = String::new();
	BufReader::new(s).read_line(&mut ack).is_ok() && ack.trim() == "ok"
}

// Listen for the files of later Jots. `wake` is called after each batch, to make the window draw a frame.
pub fn serve(listener: TcpListener, token: String, files: Sender<Vec<String>>, wake: impl Fn() + Send + 'static) {
	std::thread::spawn(move || {
		for conn in listener.incoming().flatten() {
			let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
			let mut lines = BufReader::new((&conn).take(MAX_MESSAGE)).lines().map_while(Result::ok);
			if lines.next().as_deref() != Some(token.as_str()) {
				continue;           // not from us: no answer
			}
			let batch: Vec<String> = lines.filter(|l| !l.is_empty()).collect();
			let _ = (&conn).write_all(b"ok\n");
			if files.send(batch).is_err() {
				return;             // the window is gone
			}
			wake();
		}
	});
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::mpsc;

	fn fresh(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(name);
		let _ = std::fs::remove_dir_all(&dir);
		dir
	}

	#[test]
	fn the_second_jot_hands_its_files_to_the_first() {
		let dir = fresh("jot_instance_test");
		let Claim::Server(listener, token) = claim(&dir, &[]) else { panic!("the first Jot must become the server") };
		let port = listener.local_addr().unwrap().port();
		assert!(!dir.join(LOCK_FILE).exists(), "the lock is let go once the server runs");
		let (tx, rx) = mpsc::channel();
		serve(listener, token, tx, || {});
		let files = [PathBuf::from("/a/one.txt"), PathBuf::from("/a/two words.txt")];
		assert!(matches!(claim(&dir, &files), Claim::Forwarded));
		assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), ["/a/one.txt", "/a/two words.txt"]);
		assert!(matches!(claim(&dir, &[]), Claim::Forwarded));      // no files: it still goes to the first Jot
		assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Vec::<String>::new());
		assert!(!send(port, "wrong", &[PathBuf::from("/x")]));      // someone without the token is ignored
		assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
	}

	// many Jots started at once (Open with on several files): one server, the rest forward to it
	#[test]
	fn of_jots_started_together_exactly_one_serves() {
		let dir = fresh("jot_instance_race");
		let (tx, rx) = mpsc::channel();
		let handles: Vec<_> = (0..8).map(|i| {
			let (dir, tx) = (dir.clone(), tx.clone());
			std::thread::spawn(move || match claim(&dir, &[PathBuf::from(format!("/f/{i}"))]) {
				Claim::Server(l, t) => { serve(l, t, tx, || {}); (1, 0, 0) }
				Claim::Forwarded => (0, 1, 0),
				Claim::Alone => (0, 0, 1),
			})
		}).collect();
		let sum = handles.into_iter().map(|h| h.join().unwrap()).fold((0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
		assert_eq!(sum, (1, 7, 0));
		let mut got: Vec<String> = rx.try_iter().chain(rx.recv_timeout(Duration::from_millis(200))).flatten().collect();
		got.sort();
		assert_eq!(got.len(), 7, "every forwarded file arrived: {got:?}");
	}

	// a Jot that died leaves its entry (nobody answers on that port) and maybe its lock
	#[test]
	fn a_dead_jots_leftovers_are_replaced() {
		let dir = fresh("jot_instance_stale");
		std::fs::create_dir_all(&dir).unwrap();
		let dead = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();   // closed again at once
		std::fs::write(dir.join(ENTRY_FILE), format!("{dead} sometoken")).unwrap();
		let old = std::fs::File::create(dir.join(LOCK_FILE)).unwrap();
		old.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
		drop(old);
		assert!(matches!(claim(&dir, &[]), Claim::Server(..)));
		let (port, _) = read_entry(&dir).unwrap();
		assert_ne!(port, dead);
	}

	#[test]
	fn a_fresh_lock_makes_a_jot_wait_and_then_give_up() {
		let dir = fresh("jot_instance_locked");
		std::fs::create_dir_all(&dir).unwrap();
		let _held = lock(&dir).unwrap();
		assert!(lock(&dir).is_none());
		let t = Instant::now();
		assert!(matches!(claim(&dir, &[]), Claim::Alone));
		assert!(t.elapsed() >= GIVE_UP);
	}
}