// The recovery files are written and deleted here, on a thread, so that a slow disk or a virus scanner never holds up
// typing. One thread for all of them: things happen in the order they were asked for, so a write that takes long cannot
// bring back a file that was deleted after it.

use std::sync::mpsc::{self, Sender};

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct Disk(Option<Sender<Job>>);       // the thread starts with the first job

impl Disk {
	pub fn run(&mut self, job: impl FnOnce() + Send + 'static) {
		let tx = self.0.get_or_insert_with(|| {
			let (tx, rx) = mpsc::channel::<Job>();
			std::thread::spawn(move || rx.into_iter().for_each(|job| job()));
			tx
		});
		let _ = tx.send(Box::new(job));
	}

	// until everything asked for so far is done
	pub fn wait(&mut self) {
		if self.0.is_some() {
			let (tx, rx) = mpsc::channel();
			self.run(move || { let _ = tx.send(()); });
			let _ = rx.recv();
		}
	}
}
