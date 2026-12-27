// The windows of plugins that are outside of Jot: jot.window({ external = true }). Each one is a window of the system, as
// in Neovim. What is in it is drawn like in every other window of a plugin (view/window.rs), and its keys take the same
// way (JotView::on_key), so to the plugin there is no difference.
//
// External follows the JotView: it closes itself when the plugin has closed its window, and takes over a new title or size.

use super::*;
use super::window::PAD;

// Jot has drawn a frame, so the plugins may have changed something
pub struct Drawn;

impl gpui::EventEmitter<Drawn> for JotView {}

pub struct External {
	view: Entity<JotView>,
	id: u64,
	title: String,
	has_keys: bool,
}

fn cell(j: &Jot, window: &Window) -> (f32, f32) {
	editor::cell_size(&editor::font_of(&j.font_family, j.ligatures), j.font_px, window)
}

fn pixels((cols, rows): (usize, usize), cell: (f32, f32)) -> gpui::Size<Pixels> {
	size(px(cols as f32 * cell.0 + 2.0 * PAD + 1.0), px(rows as f32 * cell.1 + 2.0 * PAD + 1.0))       // 1: for rounding
}

impl JotView {
	// the window outside of Jot that has the keyboard
	pub fn keys_outside(&self) -> Option<u64> {
		let (id, plugins) = (self.jot.window_keyboard()?, &self.jot.plugins);
		let w = plugins.outermost(plugins.windows.list.iter().find(|w| w.id == id)?);
		w.external.map(|_| w.id)
	}

	// the ones that a plugin has made since the last frame, in the middle of `window`
	pub fn open_external(&mut self, window: &Window, cx: &mut Context<Self>) {
		let (cell, keys) = (cell(&self.jot, window), self.keys_outside());
		for w in &mut self.jot.plugins.windows.list {
			let Some(e) = w.external.as_mut().filter(|e| !e.opened) else { continue };
			(e.opened, e.resize) = (true, false);
			let (id, title) = (w.id, w.title.clone());
			let size = pixels(e.size, cell);
			let options = WindowOptions {
				window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered_at(window.bounds().center(), size))),
				display_id: window.display(cx).map(|d| d.id()),
				titlebar: Some(TitlebarOptions { title: Some(title.clone().into()), ..Default::default() }),
				focus: keys == Some(id),
				is_resizable: w.resizable,
				app_id: Some("jot".to_owned()),
				icon: icon(),
				..Default::default()
			};
			let view = cx.entity();
			let opened = cx.open_window(options, move |window, cx| cx.new(|cx| External::new(view, id, title, window, cx)));
			cx.spawn(async move |this, cx| {
				let Err(e) = opened.await else { return };
				let _ = this.update(cx, |this, cx| {
					this.jot.plugins.close_and_tell(id);
					this.jot.cmd = format!("E: could not open a window: {e:#}");
					cx.notify();
				});
			}).detach();
		}
	}
}

impl External {
	fn new(view: Entity<JotView>, id: u64, title: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
		let focus = view.read(cx).focus.clone();
		focus.focus(window, cx);
		cx.observe_in(&view, window, |this, _, window, cx| this.follow(window, cx)).detach();
		cx.subscribe_in(&view, window, |this, _, _: &Drawn, window, cx| this.follow(window, cx)).detach();
		cx.observe_window_activation(window, |this, window, cx| {
			if window.is_window_active() {
				this.activated(cx);
			}
		}).detach();
		let jot = view.clone();
		window.on_window_should_close(cx, move |_, cx| {
			jot.update(cx, |v, _| {
				v.jot.plugins.close_and_tell(id);
				v.wake.now();                // and not cx.notify(): `follow` would close it too, before the system does
			});
			true
		});
		Self { view, id, title, has_keys: false }
	}

	// the user has come here
	fn activated(&mut self, cx: &mut Context<Self>) {
		let id = self.id;
		self.view.update(cx, |v, cx| {
			if v.jot.go_to_window(id) && v.jot.mode == Mode::Command {
				v.jot.set_mode(Mode::Edit);
			}
			cx.notify();
		});
	}

	// This is not left to the next frame, because a minimized window draws none.
	fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.take_over(window, cx);
		cx.notify();
	}

	// what the plugin has changed about the window itself
	fn take_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let (id, title) = (self.id, &mut self.title);
		let (open, keys) = self.view.update(cx, |v, _| {
			let (keys, cell) = (v.keys_outside() == Some(id), cell(&v.jot, window));
			let Some(w) = v.jot.plugins.window(id) else { return (false, false) };
			if w.title != *title {
				title.clone_from(&w.title);
				window.set_window_title(title);
			}
			if let Some(e) = w.external.as_mut().filter(|e| e.resize) {
				e.resize = false;
				window.resize(pixels(e.size, cell));
			}
			(true, keys)
		});
		if !open {
			return window.remove_window();
		}
		if keys && !self.has_keys && !window.is_window_active() {
			window.activate_window();            // w:focus(), or :mode window
		}
		self.has_keys = keys;
	}

	fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
		self.view.update(cx, |v, cx| {
			// when no function waits for the keys of this window, they are not for the text either
			if v.keys_outside() == Some(self.id) || v.jot.frozen() {
				v.on_key(ev, window, cx);
			}
		});
	}
}

impl Render for External {
	fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		let (id, view, list) = (self.id, self.view.clone(), self.view.clone());
		view.update(cx, |v, cx| v.tick(window, cx));
		self.take_over(window, cx);
		let (inner, colors, focus, font, font_px, cell) = self.view.update(cx, |v, cx| {
			let (cell, room) = (cell(&v.jot, window), window.viewport_size());
			let fit = |all: Pixels, cell: f32| (((f32::from(all) - 2.0 * PAD) / cell + 0.05) as usize).max(1);
			if v.jot.plugins.set_external_size(id, (fit(room.width, cell.0), fit(room.height, cell.1))) {
				v.wake.now();
			}
			let own = v.jot.plugins.window(id).map(|w| w.colors).unwrap_or_default();
			let mut inner = v.render_external(id, cell, window, cx);
			inner.extend(v.render_drag(cell, cx).map(|d| d.into_any_element()));
			(inner, v.jot.theme.window_colors(&own), v.focus.clone(), editor::font_of(&v.jot.font_family, v.jot.ligatures), v.jot.font_px, cell)
		});
		div().relative().size_full().bg(colors[0]).font(font).text_color(colors[1]).text_size(px(font_px)).line_height(px(cell.1)).whitespace_nowrap()
			.track_focus(&focus).on_key_down(cx.listener(Self::on_key))
			.children(inner)
			.child(gpui::canvas(|_, _, _| (), move |_, _, window, cx| list.update(cx, |v, cx| if v.keys_outside() == Some(id) { paint_all(&mut v.active().popup, window, cx) })).absolute().size_full())
			.children(view.read(cx).jot.frozen().then(|| div().absolute().inset_0().occlude()))
	}
}
