// Where the window was when Jot was closed, so that the next one opens there, with the same size: <config>/window
// holds "x y width height state display". Without it (or when it makes no sense) the window is 800 x 600, in the middle.

use std::path::Path;

use gpui::{App, Bounds, DisplayId, Pixels, Window, WindowBounds, point, px, size};

const FILE: &str = "window";
const DEFAULT_SIZE: (f32, f32) = (800.0, 600.0);
pub const MIN_SIZE: (f32, f32) = (320.0, 200.0);       // the window cannot be made smaller, and a smaller size in the file is not used

#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
	bounds: Bounds<Pixels>,       // of a maximized window: where it goes when it is not maximized any more
	maximized: bool,
	display: String,              // the uuid of the monitor, "-" if it has none
}

impl Placement {
	// Called with every frame and not when the window closes: a minimized window doesn't know that it was maximized,
	// and it draws no frames.
	pub fn update(last: &mut Option<Self>, window: &Window, cx: &App) {
		let now = window.window_bounds();
		let maximized = matches!(now, WindowBounds::Maximized(_));
		let mut bounds = now.get_bounds();
		// Windows gives the size from before it was snapped to a side of the screen
		if matches!(now, WindowBounds::Windowed(_)) && bounds.size != window.bounds().size {
			bounds = window.bounds();
		}
		if last.as_ref().is_some_and(|l| l.bounds == bounds && l.maximized == maximized) {
			return;
		}
		let display = window.display(cx).and_then(|d| d.uuid().ok()).map_or("-".to_owned(), |u| u.to_string());
		*last = Some(Self { bounds, maximized, display });
	}

	pub fn save(&self, config: &Path) {
		let _ = std::fs::write(config.join(FILE), self.to_text());      // best effort: the next window has another size then
	}

	fn to_text(&self) -> String {
		let Bounds { origin: o, size: s } = self.bounds;
		let state = if self.maximized { "maximized" } else { "normal" };
		format!("{} {} {} {} {state} {}\n", o.x.as_f32(), o.y.as_f32(), s.width.as_f32(), s.height.as_f32(), self.display)
	}

	fn parse(text: &str) -> Option<Self> {
		let words: Vec<&str> = text.split_whitespace().collect();
		let [x, y, w, h, state, display] = words[..] else { return None };
		let number = |t: &str| t.parse::<f32>().ok().filter(|n| n.is_finite());
		let (w, h) = (number(w)?, number(h)?);
		if w < MIN_SIZE.0 - 1.0 || h < MIN_SIZE.1 - 1.0 {      // 1: the size is rounded to the pixels of the screen
			return None;
		}
		let bounds = Bounds::new(point(px(number(x)?), px(number(y)?)), size(px(w), px(h)));
		Some(Self { bounds, maximized: state == "maximized", display: display.to_owned() })
	}
}

// for the window that is about to open: its place and its monitor
pub fn load(config: &Path, cx: &App) -> (WindowBounds, Option<DisplayId>) {
	let Some(p) = std::fs::read_to_string(config.join(FILE)).ok().and_then(|t| Placement::parse(&t)) else {
		return (WindowBounds::Windowed(Bounds::centered(None, size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)), cx)), None);
	};
	let display = cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|u| u.to_string() == p.display));
	let bounds = match &display {
		Some(d) if d.bounds().contains(&p.bounds.center()) => p.bounds,
		_ => Bounds::centered(display.as_ref().map(|d| d.id()), p.bounds.size, cx),     // the monitor is gone, or smaller now
	};
	(if p.maximized { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) }, display.map(|d| d.id()))
}

#[cfg(test)]
mod tests {
	use super::*;
	use gpui::TestAppContext;

	#[gpui::test]
	fn the_window_opens_where_it_was(cx: &mut TestAppContext) {
		let dir = std::env::temp_dir().join("jot_placement");
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		cx.update(|cx| {
			let d = cx.primary_display().unwrap();
			let id = d.uuid().unwrap().to_string();
			let rect = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
			let default = WindowBounds::Windowed(Bounds::centered(None, size(px(800.0), px(600.0)), cx));
			assert_eq!(load(&dir, cx).0, default);

			let mut p = Placement { bounds: rect(10.0, 20.5, 700.0, 500.25), maximized: false, display: id };
			p.save(&dir);
			assert_eq!(load(&dir, cx), (WindowBounds::Windowed(p.bounds), Some(d.id())));
			p.maximized = true;
			p.save(&dir);
			assert_eq!(load(&dir, cx), (WindowBounds::Maximized(p.bounds), Some(d.id())));

			// off the screen, or on a monitor that is gone: the size stays
			p.maximized = false;
			p.bounds.origin.x = px(90000.0);
			p.save(&dir);
			let middle = WindowBounds::Windowed(Bounds::centered(None, p.bounds.size, cx));
			assert_eq!(load(&dir, cx).0, middle);
			(p.bounds.origin.x, p.display) = (px(10.0), "-".into());
			p.save(&dir);
			assert_eq!(load(&dir, cx), (middle, None));

			for bad in ["", "1 2 3", "a b c d normal -", "NaN 0 700 500 normal -", "10 10 900 3 normal -"] {
				std::fs::write(dir.join(FILE), bad).unwrap();
				assert_eq!(load(&dir, cx).0, default, "{bad}");
			}
		});
	}
}
