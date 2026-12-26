// How the panel with the terminals (panel.rs) is drawn, and how keys and the mouse get to them.

use super::*;
use crate::terminal::{Frame, Mods, Mouse, Size, Span, Terminal};
use alacritty_terminal::vte::ansi::CursorShape;
use gpui::{FontStyle, FontWeight, StrikethroughStyle, UnderlineStyle, fill, point, rgb};

const EDGE: f32 = 5.0;       // the strip above the panel, to drag it by
const PAD: f32 = 5.0;        // between the border and the text, as in the editor
const BAR: f32 = 10.0;       // the scroll bar, at the right

// where the cells are on the screen, as of the last frame
#[derive(Clone, Copy, Default)]
pub struct Grid {
	x: f32,
	y: f32,
	cell_w: f32,
	cell_h: f32,
}

impl Grid {
	// the top left corner of a cell
	fn at(&self, row: usize, col: usize) -> (f32, f32) {
		(self.x + col as f32 * self.cell_w, self.y + row as f32 * self.cell_h)
	}

	// one run of text at that corner, and how wide it is; `force`: the width of every char
	fn text(&self, (x, y): (f32, f32), text: &str, run: gpui::TextRun, font_px: f32, force: Option<Pixels>, window: &Window) -> (f32, Paint) {
		let line = window.text_system().shape_line(text.to_owned().into(), px(font_px), &[run], force);
		(f32::from(line.width()), Paint::Text(point(px(x), px(y)), line, px(self.cell_h)))
	}

	// (row, column, in the right half of the cell); outside the view it is the nearest cell
	fn cell(&self, p: Point<Pixels>) -> (usize, usize, bool) {
		let col = ((f32::from(p.x) - self.x) / self.cell_w).max(0.0);
		let row = ((f32::from(p.y) - self.y) / self.cell_h).max(0.0);
		(row as usize, col as usize, col.fract() >= 0.5)
	}
}

// The thumb of the scroll bar: where it starts, and its length. The bar is `h` high and there is something to scroll.
fn thumb(h: f32, rows: usize, (history, offset): (usize, usize)) -> (f32, f32) {
	let len = (rows as f32 / (history + rows) as f32 * h).max(24.0).min(h);
	((history - offset) as f32 / history as f32 * (h - len), len)
}

// How much fits in there. A hair less than a cell counts as one: the bounds are rounded to the pixels of the screen, and
// without it a terminal would lose a row right after it started.
pub fn cells(bounds: Bounds<Pixels>, cell: (f32, f32)) -> Size {
	Size {
		cols: ((f32::from(bounds.size.width) - PAD - BAR) / cell.0 + 0.05) as u16,
		rows: (f32::from(bounds.size.height) / cell.1 + 0.05) as u16,
		cell_w: cell.0.round() as u16,
		cell_h: cell.1 as u16,
	}
}

// the mouse button that is held in a terminal
#[derive(Clone, Copy)]
pub struct Held {
	pane: usize,
	button: u8,
	bar: Option<f32>,             // the scroll bar is dragged, this far below the top of its thumb
	to_program: bool,             // the program got the press, so it gets the rest too; else text is selected
	cell: (usize, usize),
}

fn mods(m: &Modifiers) -> Mods {
	Mods { ctrl: m.control, alt: m.alt, shift: m.shift }
}

fn button(b: MouseButton) -> Option<u8> {
	match b {
		MouseButton::Left => Some(0),
		MouseButton::Middle => Some(1),
		MouseButton::Right => Some(2),
		_ => None,
	}
}

impl JotView {
	// the terminal that has the keyboard
	pub fn typing_in(&self) -> Option<&Terminal> {
		self.jot.term().filter(|_| self.jot.mode == Mode::Edit && self.jot.window_keyboard().is_none())
	}

	// Ctrl+Shift+arrows: from the text down to the terminals, from one to the next, and back up
	pub fn panel_key(&mut self, key: &str, m: Modifiers) -> bool {
		if !(m.control && m.shift) || m.alt || self.jot.mode != Mode::Edit {
			return false;
		}
		let p = &mut self.jot.panel;
		match (key, p.focused().is_some()) {
			("down", false) => return p.enter(),
			("up", true) => self.jot.focus_text(),
			("left" | "right", true) => p.step(key == "right"),
			_ => return false,
		}
		true
	}

	// how much fits in the panel, also while it is closed: a terminal that starts wants to know
	pub fn measure_panel(&mut self, width: f32, bottom: f32, title_h: f32, cell: (f32, f32)) {
		let room = ((bottom - 2.0 * (title_h + 4.0) - EDGE) / cell.1 - 3.0).max(1.0);       // the text above it keeps a few rows
		self.jot.panel.size = Size {
			cols: ((width - 4.0 - PAD - BAR) / cell.0 + 0.05) as u16,
			rows: self.jot.panel.rows.min(room as u16),
			cell_w: cell.0.round() as u16,
			cell_h: cell.1 as u16,
		};
	}

	// how much of the window render_panel takes
	pub fn panel_height(&self, title_h: f32, row_h: f32) -> f32 {
		if self.jot.panel.is_visible() { EDGE + title_h + 4.0 + self.jot.panel.size.rows as f32 * row_h + 2.0 } else { 0.0 }
	}

	// `bottom`: where it ends, in the window
	pub fn render_panel(&mut self, bottom: f32, title_h: f32, row_h: f32, cx: &mut Context<Self>) -> Div {
		let j = &self.jot;
		let t = &j.theme;
		let text_h = title_h;
		let title_h = title_h + 4.0;
		let height = j.panel.size.rows as f32 * row_h;
		let focused = j.panel.focused().map(|p| p.n);
		let several = j.panel.visible().count() > 1;
		let panes = j.panel.visible().enumerate().map(|(i, p)| {
			let n = p.n;
			let on = focused == Some(n);
			div().flex().flex_col().flex_1().min_w_0().h_full().when(i > 0, |d| d.border_l_2().border_color(t.border))
				.child(div().flex_none().h(px(title_h)).px(px(5.0)).pt(px(2.0)).overflow_hidden().text_size(px(j.status_font_px)).line_height(px(text_h))
					.bg(if on { t.sbackground } else { t.cborder })
					.text_color(if on || !several { t.font } else { t.font.opacity(0.7) })
					.debug_selector(move || format!("terminal{n}"))
					.child(p.title())
					.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
						this.jot.set_mode(Mode::Edit);
						this.jot.panel.go_to(n);
						this.after_input(window, cx);
					})))
				.child(div().flex_1().min_h_0().child(TerminalArea { view: cx.entity(), n }))
		}).collect::<Vec<_>>();
		div().flex_none().flex().flex_col().px(px(2.0)).pb(px(2.0))
			.child(div().id("edge").flex_none().h(px(EDGE)).cursor(CursorStyle::ResizeUpDown)
				.debug_selector(|| "edge".into())
				.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
					this.resizing = Some(bottom - title_h - EDGE / 2.0);
					cx.notify();
				})))
			.child(div().flex().w_full().h(px(title_h + height)).children(panes))
	}

	// the edge of the panel follows the mouse
	pub fn drag_edge(&mut self, y: f32, pressed: bool, row_h: f32) -> bool {
		let Some(bottom) = self.resizing.filter(|_| pressed) else {
			self.resizing = None;
			return false;
		};
		self.jot.panel.rows = ((bottom - y) / row_h).round().clamp(1.0, 200.0) as u16;
		true
	}

	// the thumb of the scroll bar follows the mouse; `y` is from the top of the terminal, which is `h` high
	fn drag_bar(&self, y: f32, h: f32) {
		let Some((held, grab)) = self.held.and_then(|h| Some((h, h.bar?))) else { return };
		let Some(t) = self.jot.panel.get(held.pane).map(|p| &p.term) else { return };
		let (history, offset) = t.history();
		if history > 0 {
			let (_, len) = thumb(h, t.size().rows as usize, (history, offset));
			let top = ((y - grab) / (h - len).max(1.0)).clamp(0.0, 1.0);
			t.scroll_to(history - (top * history as f32).round() as usize);
		}
	}

	// A key while a terminal has the keyboard. The program gets all of them, except for the few that Jot needs so that
	// you can always get out. None: this one is for Jot. Some(false): it is text, which arrives as such.
	pub fn terminal_key(&mut self, key: &str, m: Modifiers, cx: &mut Context<Self>) -> Option<bool> {
		let running = self.typing_in()?.exit().is_none();
		let shifted = m.control && m.shift && !m.alt;
		match key {
			"copy" => return Some(self.terminal_copy(cx)),
			"paste" => return Some(self.paste(cx)),
			"c" if shifted || m.platform => return Some(self.terminal_copy(cx)),
			"c" if m.control && !running => return Some(self.terminal_copy(cx)),      // nothing to interrupt
			"v" if shifted || m.platform => return Some(self.paste(cx)),
			"insert" if m.control => return Some(self.terminal_copy(cx)),
			"insert" if m.shift => return Some(self.paste(cx)),
			"g" if m.control && !m.shift && !m.alt => {       // whatever :map says: it is the way out
				self.jot.apply_key(":");
				return Some(true);
			}
			_ => {}
		}
		if self.jot.shortcut(key, m).is_some_and(|(_, text)| text.starts_with(":term")) {
			return None;                  // the key that opened the panel closes it too
		}
		if key == "enter" && !running && !m.modified() {
			self.jot.go_on();
			return Some(true);
		}
		let t = self.jot.term()?;
		if (m.shift || !running) && !m.control && !m.alt && matches!(key, "pageup" | "pagedown") {
			t.scroll_page(key == "pageup");
			return Some(true);
		}
		let zoom = m.control && !m.alt && matches!(key, "=" | "+" | "-" | "0");
		if !running || zoom || shifted || m.platform || (m.control && matches!(key, "tab" | "pageup" | "pagedown")) {
			return None;
		}
		Some(t.key(key, mods(&m)))
	}

	fn terminal_mouse_down(&mut self, n: usize, b: u8, ev: &MouseDownEvent, grid: &Grid, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
		if self.jot.mode == Mode::Command {
			self.jot.set_mode(Mode::Edit);        // the keyboard goes where the click went
		}
		self.jot.panel.go_to(n);
		let Some(t) = self.jot.term() else { return };
		let (row, col, right) = grid.cell(ev.position);
		let (h, history) = (f32::from(bounds.size.height), t.history());
		if b == 0 && ev.position.x > bounds.right() - px(BAR) && history.0 > 0 {
			let (top, len) = thumb(h, t.size().rows as usize, history);
			let on = f32::from(ev.position.y - bounds.top()) - top;
			let grab = if (0.0..=len).contains(&on) { on } else { len / 2.0 };      // beside the thumb: it jumps there
			self.held = Some(Held { pane: n, button: b, bar: Some(grab), to_program: false, cell: (row, col) });
			self.drag_bar(f32::from(ev.position.y - bounds.top()), h);
			return cx.notify();
		}
		let to_program = t.mouse(Mouse::Press(b), row, col, mods(&ev.modifiers));
		if to_program || b == 0 {
			if !to_program {
				t.select_start(row, col, right, ev.click_count);
			}
			self.held = Some(Held { pane: n, button: b, bar: None, to_program, cell: (row, col) });
		}
		self.after_input(window, cx);
	}

	fn terminal_mouse_drag(&mut self, n: usize, at: Point<Pixels>, grid: &Grid, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
		let Some(held) = self.held.as_mut().filter(|h| h.pane == n) else { return };
		if held.bar.is_some() {
			self.drag_bar(f32::from(at.y - bounds.top()), f32::from(bounds.size.height));
			return cx.notify();
		}
		let Some(t) = self.jot.panel.get(n).map(|p| &p.term) else { return };
		let (row, col, right) = grid.cell(at);
		if !held.to_program {
			t.select_to(row, col, right);
		} else if held.cell != (row, col) {
			held.cell = (row, col);
			t.mouse(Mouse::Drag(held.button), row, col, Mods::default());
		}
		cx.notify();
	}

	fn terminal_wheel(&mut self, n: usize, ev: &ScrollEvent, grid: &Grid) {
		let dy = f32::from(ev.delta.pixel_delta(px(grid.cell_h)).y);
		if editor::command(&ev.modifiers) {
			return self.jot.wheel_zoom(dy);
		}
		let Some(t) = self.jot.panel.get(n).map(|p| &p.term) else { return };
		self.wheel_rest += dy / grid.cell_h;      // a touchpad moves by less than a line at a time
		let lines = self.wheel_rest.trunc();
		self.wheel_rest -= lines;
		let (row, col, _) = grid.cell(ev.position);
		if lines != 0.0 {
			t.wheel(lines as i32, row, col);
		}
	}

	fn terminal_copy(&self, cx: &mut Context<Self>) -> bool {
		if let Some(text) = self.jot.term().and_then(|t| t.selected_text()) {
			cx.write_to_clipboard(ClipboardItem::new_string(text));
		}
		true
	}
}

// The element that draws one terminal.
pub struct TerminalArea {
	pub view: Entity<JotView>,
	pub n: usize,
}

impl TerminalArea {
	fn draw(this: &mut JotView, n: usize, bounds: Bounds<Pixels>, active: bool, window: &mut Window) -> (Grid, Vec<Paint>) {
		let j = &mut this.jot;
		let font = editor::font_of(&j.font_family, false);     // no ligatures: every char has its own cell
		let (cell_w, cell_h) = editor::cell_size(&font, j.font_px, window);
		let (x, y, w, h) = (f32::from(bounds.left()), f32::from(bounds.top()), f32::from(bounds.size.width), f32::from(bounds.size.height));
		let grid = Grid { x: x + PAD, y, cell_w, cell_h };
		let term_size = cells(bounds, (cell_w, cell_h));
		let (palette, background) = (j.term_palette(), j.term_background());
		let mut out = vec![quad(x, y, w, h, background)];
		let Some(p) = j.panel.panes.iter_mut().find(|p| p.n == n) else { return (grid, out) };
		if p.full {
			j.panel.full_size = term_size;
		}
		let t = &mut p.term;
		t.resize(term_size);
		let Frame { rows, cursor, offset, history } = t.frame(&palette);
		let color = |c: [u8; 3]| rgb(u32::from_be_bytes([0, c[0], c[1], c[2]]));
		for (row, spans) in rows.iter().enumerate() {
			for s in spans {
				let (sx, sy) = grid.at(row, s.col);
				if let Some(bg) = if s.selected { Some(j.theme.selection) } else { s.bg.map(color) } {
					out.push(quad(sx, sy, s.cells as f32 * cell_w, cell_h, bg));
				}
			}
			for s in spans.iter().filter(|s| s.underline || s.strike || !s.text.trim().is_empty()) {
				// every char at its own cell, also when it comes from another font; a wide char is alone in its span
				let force = (s.cells == s.text.chars().count()).then_some(px(cell_w));
				out.push(grid.text(grid.at(row, s.col), &s.text, text_run(s, &font, color(s.fg)), j.font_px, force, window).1);
			}
		}
		if let Some(cursor) = cursor {
			draw_cursor(j, &grid, cursor, active, background, &font, window, &mut out);
		}
		if history > 0 {
			let (top, len) = thumb(h, rows.len(), (history, offset));
			let held = this.held.is_some_and(|h| h.pane == n && h.bar.is_some());
			out.push(quad(x + w - BAR + 2.0, y + top, BAR - 4.0, len, j.theme.font.opacity(if held { 0.6 } else { 0.35 })));
		}
		(grid, out)
	}
}

// The caret of the program, and at it what an input method is composing.
fn draw_cursor(j: &mut Jot, grid: &Grid, (row, col, shape): (usize, usize, CursorShape), active: bool, background: Rgba, font: &gpui::Font, window: &Window, out: &mut Vec<Paint>) {
	let (x, y) = grid.at(row, col);
	let Grid { cell_w, cell_h, .. } = *grid;
	let c = j.theme.caret;
	let cell = Bounds::new(point(px(x), px(y)), size(px(cell_w), px(cell_h)));
	if !active {
		return out.push(Paint::Quad(gpui::outline(cell, c.opacity(0.5), gpui::BorderStyle::Solid)));
	}
	j.ed.caret_bounds = cell;      // for input methods
	out.push(match shape {
		CursorShape::Beam => quad(x, y, 2.0, cell_h, c),
		CursorShape::Underline => quad(x, y + cell_h - 2.0, cell_w, 2.0, c),
		_ => quad(x, y, cell_w, cell_h, c.opacity(0.5)),
	});
	if !j.ed.composing.is_empty() {
		let mut run = crate::syntax::run(font, j.ed.composing.len(), j.theme.font);
		run.underline = Some(UnderlineStyle { thickness: px(1.0), color: None, wavy: false });
		let (width, text) = grid.text((x, y), &j.ed.composing, run, j.font_px, None, window);
		out.push(quad(x, y, width, cell_h, background));
		out.push(text);
	}
}

fn quad(x: f32, y: f32, w: f32, h: f32, color: Rgba) -> Paint {
	Paint::Quad(fill(Bounds::new(point(px(x), px(y)), size(px(w), px(h))), color))
}

fn text_run(s: &Span, font: &gpui::Font, color: Rgba) -> gpui::TextRun {
	let mut run = crate::syntax::run(font, s.text.len(), color);
	if s.bold {
		run.font.weight = FontWeight::BOLD;
	}
	if s.italic {
		run.font.style = FontStyle::Italic;
	}
	run.underline = s.underline.then(|| UnderlineStyle { thickness: px(1.0), color: None, wavy: false });
	run.strikethrough = s.strike.then(|| StrikethroughStyle { thickness: px(1.0), color: None });
	run
}

impl Element for TerminalArea {
	type RequestLayoutState = ();
	type PrepaintState = (Hitbox, Grid, Vec<Paint>);

	fn id(&self) -> Option<ElementId> {
		None
	}

	fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
		None
	}

	fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
		(fill_parent(window, cx), ())
	}

	fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Self::PrepaintState {
		let (grid, paint) = self.view.update(cx, |this, _| {
			let active = this.jot.mode == Mode::Edit && window.is_window_active() && this.jot.pane().is_some_and(|p| p.n == self.n);
			Self::draw(this, self.n, bounds, active, window)
		});
		(window.insert_hitbox(bounds, HitboxBehavior::Normal), grid, paint)
	}

	fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), (hitbox, grid, list): &mut Self::PrepaintState, window: &mut Window, cx: &mut App) {
		let this = self.view.read(cx);
		let (n, focus) = (self.n, this.focus.clone());
		if this.jot.mode == Mode::Edit && this.jot.pane().is_some_and(|p| p.n == n) {
			window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);
		}
		window.set_cursor_style(CursorStyle::IBeam, hitbox);
		window.with_content_mask(Some(ContentMask { bounds }), |window| paint_all(list, window, cx));

		let (grid, hit) = (*grid, hitbox.clone());
		on_mouse(&self.view, window, move |this, ev: &MouseDownEvent, window, cx| {
			if let Some(b) = button(ev.button) && hit.is_hovered(window) {
				focus.focus(window, cx);
				this.terminal_mouse_down(n, b, ev, &grid, bounds, window, cx);
			}
		});
		on_mouse(&self.view, window, move |this, ev: &MouseMoveEvent, _, cx| {
			if ev.pressed_button.is_some() {
				this.terminal_mouse_drag(n, ev.position, &grid, bounds, cx);
			}
		});
		on_mouse(&self.view, window, move |this, ev: &MouseUpEvent, _, cx| {
			let Some(held) = this.held.take_if(|h| h.pane == n && Some(h.button) == button(ev.button)) else { return };
			if held.to_program && let Some(p) = this.jot.panel.get(n) {
				let (row, col, _) = grid.cell(ev.position);
				p.term.mouse(Mouse::Release(held.button), row, col, Mods::default());
			}
			cx.notify();
		});
		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &ScrollEvent, window, cx| {
			if hit.should_handle_scroll(window) {
				this.terminal_wheel(n, ev, &grid);
				cx.notify();
			}
		});
	}
}
