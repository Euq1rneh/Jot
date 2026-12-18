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
