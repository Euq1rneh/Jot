// How a background thread asks for a new frame. gpui only draws when it is told that something changed, so whatever
// finishes on another thread (a parse, a language server, a file handed over by a second Jot) calls `now`, and
// whatever has to look again later calls `after`. view.rs holds the other end and draws the window.
// The default one is connected to nothing (the tests).

use std::time::Duration;

#[derive(Clone, Default)]
pub struct Wake(Option<async_channel::Sender<Duration>>);

impl Wake {
	pub fn new() -> (Self, async_channel::Receiver<Duration>) {
		let (tx, rx) = async_channel::unbounded();
		(Self(Some(tx)), rx)
	}

	pub fn now(&self) {
		self.after(Duration::ZERO);
	}

	pub fn after(&self, wait: Duration) {
		if let Some(tx) = &self.0 {
			let _ = tx.try_send(wait);      // the window is gone: nobody to wake
		}
	}
}
