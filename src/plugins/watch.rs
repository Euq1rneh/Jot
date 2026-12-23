// jot.watch: has a folder or a file changed? (vim.uv.new_fs_event in Neovim)
//
// One thread looks at the time of the last change of each of them, twice a second. A folder gets a new time when something in
// it is added, removed or renamed. No handle stays open, so other programs can delete or rename what is watched.
// ponytail: no notifications of the system, which need a crate or code for each system. A network drive or a FAT disk that
// does not keep the time of a folder reports nothing.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::Duration;

use crate::buffer::{Stamp, stamp};
use crate::wake::Wake;

const EVERY: Duration = Duration::from_millis(500);
const AT_MOST: u32 = 5;                   // what keeps changing is reported each time after so many looks

struct Watch {
	n: i64,
	path: PathBuf,
	told: Option<Stamp>,                  // as it was reported last; None: it is not there
	last: Option<Stamp>,                  // as it was at the last look
	looks: u32,                           // since it changed
}

impl Watch {
	// Many changes at once are one: it is reported when it was the same twice. What happens after that has a new time, or
	// was there already when the function that is told looks at it.
	fn look(&mut self, now: Option<Stamp>) -> bool {
		let settled = now == self.last;
		self.last = now;
		if now == self.told {
			self.looks = 0;
			return false;
		}
		self.looks += 1;
		if !settled && self.looks < AT_MOST {
			return false;
		}
		(self.told, self.looks) = (now, 0);
		true
	}
}

pub struct Watches {
	list: Arc<Mutex<Vec<Watch>>>,
	running: bool,
	tx: mpsc::Sender<i64>,
	rx: mpsc::Receiver<i64>,
	changed: VecDeque<i64>,
}

impl Default for Watches {
	fn default() -> Self {
		let (tx, rx) = mpsc::channel();
		Self { list: Arc::default(), running: false, tx, rx, changed: VecDeque::new() }
	}
}

impl Watches {
	pub fn add(&mut self, n: i64, path: PathBuf, wake: &Wake) {
		let now = stamp(&path);           // here and not in the thread: what changes from now on counts
		self.list.lock().unwrap().push(Watch { n, path, told: now, last: now, looks: 0 });
		if !self.running {
			let (list, tx, wake) = (Arc::downgrade(&self.list), self.tx.clone(), wake.clone());
			self.running = true;
			std::thread::spawn(move || run(list, tx, wake));
		}
	}

	pub fn remove(&mut self, n: i64) {
		self.list.lock().unwrap().retain(|w| w.n != n);
		self.changed.retain(|c| *c != n);
	}

	pub fn next(&mut self) -> Option<i64> {
		self.changed.extend(self.rx.try_iter());
		self.changed.pop_front()
	}

	#[cfg(test)]
	pub fn len(&self) -> usize {
		self.list.lock().unwrap().len()
	}
}

// until Jot is gone
fn run(list: Weak<Mutex<Vec<Watch>>>, tx: mpsc::Sender<i64>, wake: Wake) {
	loop {
		std::thread::sleep(EVERY);
		let Some(list) = list.upgrade() else { return };
		let paths: Vec<(i64, PathBuf)> = list.lock().unwrap().iter().map(|w| (w.n, w.path.clone())).collect();
		// without the lock: a disk that sleeps takes seconds
		let stamps: Vec<_> = paths.into_iter().map(|(n, path)| (n, stamp(&path))).collect();
		let mut any = false;
		for w in list.lock().unwrap().iter_mut() {
			let Some((_, now)) = stamps.iter().find(|s| s.0 == w.n) else { continue };
			if w.look(*now) {
				any = true;
				let _ = tx.send(w.n);
			}
		}
		if any {
			wake.now();
		}
	}
}

#[test]
fn many_changes_are_reported_once_they_stop_or_now_and_then() {
	let at = |s| Some((std::time::UNIX_EPOCH + Duration::from_secs(s), 0));
	let mut w = Watch { n: 1, path: PathBuf::new(), told: at(0), last: at(0), looks: 0 };
	let told = |w: &mut Watch, times: &[u64]| times.iter().map(|t| w.look(at(*t)) as u8).collect::<Vec<_>>();
	assert_eq!(told(&mut w, &[0, 1, 2, 2, 2]), [0, 0, 0, 1, 0]);
	assert_eq!(told(&mut w, &[3, 4, 5, 6, 7, 8, 9, 9]), [0, 0, 0, 0, 1, 0, 0, 1]);
	assert_eq!((w.look(None), w.look(None), w.look(None)), (false, true, false));      // it is deleted
}
