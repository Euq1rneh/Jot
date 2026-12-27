// How the windows of plugins (plugins/windows.rs) are drawn, and how keys and the mouse get to them.

use super::*;
use crate::plugins::windows::{Border, Place, Side, TextSize, TitlePos, Win, WinEvent};

pub const PAD: f32 = 5.0;        // the editor starts its text this far from the left

type Strip = (u64, (f32, f32));      // a window beside the text (or outside of Jot), and where its cells start

// The title or the footer of a window: its text, and the row that it is in.
struct Label<'a> {
	name: &'static str,
	text: &'a str,
	pos: TitlePos,
	scale: f32,                  // of the font size
	top: f32,
	height: f32,
	outer: (f32, f32),           // the part of the row that is outside of the line around the window: from where on, and how much
}

impl JotView {
	// Over everything but the status and the command bar, which start at `bottom`. While a call of a plugin has the keyboard,
	// a layer behind its windows keeps the mouse from the rest of Jot. Those with a side are beside the text, which is
	// between `beside`; the second result is how much room they take from it, left and right.
	pub fn render_windows(&mut self, width: f32, bottom: f32, beside: (f32, f32), cell: (f32, f32), window: &Window, cx: &mut Context<Self>) -> (Vec<gpui::AnyElement>, (f32, f32)) {
		let size = ((width / cell.0 + 0.05) as usize, (bottom.max(0.0) / cell.1 + 0.05) as usize);
		let height = (beside.1 - beside.0).max(0.0);
		if self.jot.plugins.set_size(size, (height / cell.1 + 0.05) as usize) {
			self.wake.now();
		}
		let (mut out, strips, room) = self.render_strips(width, (beside.0, height), cell);
		// from the back to the front: beside the text, the others that stay open, the layer, the rest
		let plugins = &self.jot.plugins;
		let mut all: Vec<&Win> = plugins.windows.list.iter().filter(|w| plugins.outermost(w).external.is_none()).collect();
		all.sort_by_key(|w| if !w.keep { 2 } else if plugins.outermost(w).side.is_none() { 1 } else { 0 });
		let (kept, others) = all.split_at(all.iter().filter(|w| w.keep).count());
		for w in kept {
			self.render_window(w, &strips, cell, window, cx, &mut out);
		}
		if self.jot.window_keyboard().is_some_and(|id| !plugins.is_kept(id)) {
			out.push(div().debug_selector(|| "outside".into()).absolute().inset_0().occlude()
				.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
					this.jot.plugins.window_event(WinEvent::new(0, "outside"));
					cx.notify();
				})).into_any_element());
		}
		for w in others {
			self.render_window(w, &strips, cell, window, cx, &mut out);
		}
		(out, room)
	}

	// A strip for each window beside the text, the first one at the edge. Also from where on the cells of these windows
	// count, and how much room all of them take, left and right.
	fn render_strips(&self, width: f32, (top, height): (f32, f32), cell: (f32, f32)) -> (Vec<gpui::AnyElement>, Vec<Strip>, (f32, f32)) {
		let (t, plugins) = (&self.jot.theme, &self.jot.plugins);
		let (mut out, mut strips) = (Vec::new(), Vec::new());
		let (mut room_left, mut room_right) = (0.0, 0.0);
		for w in &plugins.windows.list {
			let Some(side) = w.side else { continue };
			let p = plugins.place(w);
			let bare = plugins.border(w) == Border::None;
			let strip = (p.padding[3] + p.cols + p.padding[1] + if bare { 0 } else { 2 }) as f32 * cell.0 + if bare { 2.0 * PAD } else { 0.0 };
			let x = if side == Side::Left { room_left } else { width - room_right - strip };
			*(if side == Side::Left { &mut room_left } else { &mut room_right }) += strip;
			let [background, _, line, ..] = t.window_colors(&w.colors);
			out.push(div().absolute().left(px(x)).top(px(top)).w(px(strip)).h(px(height)).occlude()
				.bg(if bare { background } else { t.background })
				.when(bare, |d| d.border_color(line).map(|d| if side == Side::Left { d.border_r_1() } else { d.border_l_1() }))
				.into_any_element());
			strips.push((w.id, (x + if bare { PAD } else { 0.0 }, top)));
		}
		(out, strips, (room_left, room_right))
	}

	// the box of a window with its text, and then its title and footer
	fn render_window(&self, w: &Win, strips: &[Strip], cell: (f32, f32), window: &Window, cx: &mut Context<Self>, out: &mut Vec<gpui::AnyElement>) {
		let (id, plugins) = (w.id, &self.jot.plugins);
		let Place { x, y, cols, rows, padding } = plugins.place(w);
		let (dx, dy) = strips.iter().find(|s| s.0 == plugins.outermost(w).id).map_or((0.0, 0.0), |s| s.1);
		let [top, right, bottom, left] = padding.map(|n| n as f32);
		let (top, right, bottom, left) = (top * cell.1, right * cell.0, bottom * cell.1, left * cell.0);
		let (x, y, cols, rows) = (x as f32 * cell.0 + dx, y as f32 * cell.1 + dy, cols as f32 * cell.0, rows as f32 * cell.1);
		let width = left + cols + right;
		let border = plugins.border(w);
		let border_color = self.jot.theme.window_colors(&w.colors)[2];

		// the row of the title and of the footer is never lower than one of the text
		let title = self.label_scale(&w.title, w.title_size, border, padding[0], width - cell.0, window);
		let footer = self.label_scale(&w.footer, w.footer_size, border, padding[2], width - cell.0, window);
		let high = |scale: Option<f32>| scale.unwrap_or(1.0).max(1.0) * cell.1;
		// between the text and the edge; the children of the box start inside of the line at the edge
		let side = if border == Border::None { PAD } else { (cell.0 - 1.0).max(PAD + 1.0) };
		let beyond = |scale: Option<f32>| match border {
			Border::None => 0.0,
			Border::Solid => if scale.is_some() { cell.1 } else { cell.1 / 2.0 },
			_ => cell.1 - high(scale) / 2.0,
		};
		let (above, below) = (beyond(title), beyond(footer));
		// `all`: with the second line of a double one
		let (line, all) = match border {
			Border::None | Border::Solid => (0.0, 0.0),
			Border::Bold => (2.0, 2.0),
			Border::Double => (1.0, 3.0),
			_ => (1.0, 1.0),
		};
		out.push(div().absolute().left(px(x - left - side)).top(px(y - top - above)).w(px(width + 2.0 * side)).h(px(above + top + rows + bottom + below)).occlude()
			.bg(self.jot.theme.window_colors(&w.colors)[0]).border(px(line)).border_color(border_color).when(border == Border::Rounded, |d| d.rounded(px(5.0)))
			.text_size(px(self.jot.font_px)).line_height(px(cell.1))
			.when(border == Border::Double, |d| d.child(div().absolute().inset(px(1.0)).border_1().border_color(border_color)))
			// inside of the border, which is where the children start; the right edge gets a hair more for rounding
			.child(div().absolute().left(px(left + side - line - PAD)).top(px(above + top - line)).w(px(cols + PAD + 1.0)).h(px(rows))
				.debug_selector(move || format!("window{id}"))
				.child(WindowArea { view: cx.entity(), id }))
			.into_any_element());

		let over = |height: f32| if border == Border::Solid { 0.0 } else { (height - all) / 2.0 };
		if let Some(scale) = title {
			let (height, over) = (high(title), over(high(title)));
			let label = Label { name: "title", text: &w.title, pos: w.title_pos, scale, top: y - top - above - over, height, outer: (0.0, over) };
			out.push(self.render_label(w, label, x - left, width, cell.0));
		}
		if let Some(scale) = footer {
			let (height, over) = (high(footer), over(high(footer)));
			let label = Label { name: "footer", text: &w.footer, pos: w.footer_pos, scale, top: y + rows + bottom + below + over - height, height, outer: (height - over, over) };
			out.push(self.render_label(w, label, x - left, width, cell.0));
		}
		let area = (x - left, y - top, width, top + rows + bottom);
		out.extend(drag::handles(w, border, area, cell).into_iter().map(|h| self.render_handle(w, h, cx)));
	}

	// What is in a window outside of Jot: its text, and the windows in it.
	pub fn render_external(&self, id: u64, cell: (f32, f32), window: &Window, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
		let plugins = &self.jot.plugins;
		let mut out = Vec::new();
		for w in plugins.windows.list.iter().filter(|w| plugins.outermost(w).id == id) {
			if w.id != id {
				self.render_window(w, &[(id, (PAD, PAD))], cell, window, cx, &mut out);
				continue;
			}
			let p = plugins.place(w);
			let (x, y, cols, rows) = (p.x as f32 * cell.0, p.y as f32 * cell.1, p.cols as f32 * cell.0, p.rows as f32 * cell.1);
			out.push(div().absolute().left(px(x)).top(px(PAD + y)).w(px(cols + PAD + 1.0)).h(px(rows)).debug_selector(move || format!("window{id}"))
				.child(WindowArea { view: cx.entity(), id })
				.into_any_element());
		}
		out
	}

	// How large a title or a footer is, None if there is none. A large one has got a row of the inside for that (Win::padding),
	// unless there is no room: `rows` is how many it has. `room`: how long it can be.
	fn label_scale(&self, text: &str, size: TextSize, border: Border, rows: usize, room: f32, window: &Window) -> Option<f32> {
		if text.is_empty() || border == Border::None {
			return None;
		}
		Some(match size {
			TextSize::Part(p) if rows == 0 => p.min(1.0),
			TextSize::Part(p) => p,
			TextSize::Fit => {
				let run = crate::syntax::run(&editor::font_of(&self.jot.font_family, self.jot.ligatures), text.len(), self.jot.theme.font);
				let long = f32::from(window.text_system().shape_line(text.to_owned().into(), px(self.jot.font_px), &[run], None).width);
				((room - 1.0) / long.max(1.0)).clamp(TextSize::SMALLEST, 1.0)
			}
		})
	}

	// Beside the box and not in it: gpui draws a border after the children, so it would run through the text.
	fn render_label(&self, w: &Win, label: Label, left: f32, width: f32, cell_w: f32) -> gpui::AnyElement {
		let (id, name, t) = (w.id, label.name, &self.jot.theme);
		let [background, _, _, color, _] = t.window_colors(&w.colors);
		// It interrupts the line. What is outside of the line is not in the window, so there it has the color of what is
		// behind: the window that this one is in, or the text.
		let behind = w.parent.and_then(|p| self.jot.plugins.windows.list.iter().find(|w| w.id == p)).map_or(t.background, |p| t.window_colors(&p.colors)[0]);
		div().absolute().left(px(left)).top(px(label.top)).w(px(width)).h(px(label.height)).flex()
			.text_size(px(self.jot.font_px * label.scale)).line_height(px(label.height))
			.map(|d| match label.pos {
				TitlePos::Left => d.justify_start(),
				TitlePos::Center => d.justify_center(),
				TitlePos::Right => d.justify_end(),
			})
			.child(div().relative().max_w_full().h_full().px(px(cell_w / 2.0)).overflow_hidden().whitespace_nowrap().text_color(color)
				.debug_selector(move || format!("{name}{id}"))
				.child(div().absolute().inset_0().bg(background))
				.child(div().absolute().left_0().right_0().top(px(label.outer.0)).h(px(label.outer.1)).bg(behind))
				.child(div().relative().child(label.text.to_owned())))
			.into_any_element()
	}

	// False: it is text, and comes back through replace_text_in_range.
	pub fn window_key(&mut self, id: u64, key: &str, m: Modifiers, cx: &mut Context<Self>) -> bool {
		self.jot.pending.clear();
		if key == "escape" && m == Modifiers::shift() {
			self.jot.close_windows();
			return true;
		}
		if self.window_list_key(id, key, m, cx) {
			return true;
		}
		let cmd = editor::command(&m) && !m.alt;
		let (typing, multiline) = self.jot.plugins.window(id).map_or((false, false), |w| (w.input, w.multiline));
		// one Esc for the other cursors, as in the text: it would close the window of most plugins
		if multiline && key == "escape" && !m.modified() && let Some(w) = self.jot.plugins.window(id) && !w.ed.extra.is_empty() {
			w.ed.extra.clear();
			return true;
		}
		if typing {
			if self.clipboard_key(key, m, cx) {
				return true;
			}
			let edits = match key {
				"left" | "right" | "home" | "end" | "backspace" | "delete" => true,
				"a" | "z" | "y" => cmd,
				// Tab and Ctrl+Enter are left for the plugin: to go to its next window, and to say that the text is done
				"up" | "down" | "pageup" | "pagedown" => multiline,
				"enter" => multiline && (!m.modified() || m == Modifiers::shift()),
				"d" => multiline && cmd,
				_ => false,
			};
			if edits {
				self.window_input(id, Event::Key(key.to_owned(), m), cx);
				return true;
			}
		}
		let named = key.chars().count() > 1 && key != "space";
		if !named && !m.control && !m.platform && !m.alt {
			return false;                // a character
		}
		let label = key_label(&[Keystroke { modifiers: m, key: key.to_owned(), key_char: None }]);
		self.jot.plugins.window_event(WinEvent { text: Some(label), ..WinEvent::new(id, "key") });
		true
	}

	// The keys of the list of `complete`: Ctrl+Space opens it, the others are only its own while it is open.
	fn window_list_key(&mut self, id: u64, key: &str, m: Modifiers, cx: &mut Context<Self>) -> bool {
		let Some(w) = self.jot.plugins.window(id).filter(|w| w.completes) else { return false };
		let open = w.ed.completing() && !m.modified();
		match key {
			"space" if m == Modifiers::control() => {
				self.jot.complete_window(id);
				self.window_typed(id);
			}
			"escape" if open => { w.ed.close_completion(); }
			"up" | "down" | "enter" | "tab" if open => self.window_input(id, Event::Key(key.to_owned(), m), cx),
			_ => return false,
		}
		true
	}

	// the plugin is told about the text, if it has changed
	fn window_typed(&mut self, id: u64) {
		let Some(w) = self.jot.plugins.window(id) else { return };
		if std::mem::take(&mut w.ed.changed) {
			let text = w.text();
			self.jot.plugins.window_event(WinEvent { text: Some(text), ..WinEvent::new(id, "text") });
		}
	}

	// typed or pasted text, and the keys that edit it
	pub fn window_input(&mut self, id: u64, ev: Event, cx: &mut Context<Self>) {
		let Some(w) = self.jot.plugins.window(id) else { return };
		if !w.input {
			// a window without a line to type in gets characters as keys
			if let Event::Text(t) = ev {
				let key = if t == " " { "space".to_owned() } else { t };
				self.jot.plugins.window_event(WinEvent { text: Some(key), ..WinEvent::new(id, "key") });
			}
			return;
		}
		let ev = if w.multiline { ev } else { ev.in_one_line() };
		let mut copied = None;
		w.ed.handle_event(&ev, &mut copied);
		w.ed.comp_request = None;
		self.window_typed(id);
		if let Some(text) = copied {
			cx.write_to_clipboard(ClipboardItem::new_string(text));
		}
	}

	fn window_mouse_down(&mut self, id: u64, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
		if self.jot.go_to_window(id) && self.jot.mode == Mode::Command {
			self.jot.set_mode(Mode::Edit);        // the keyboard goes where the click went
		}
		let Some(w) = self.jot.plugins.window(id) else { return };
		if w.input {
			w.ed.mouse_down(ev.position, ev.click_count, ev.modifiers, window);
			self.jot.plugins.click_input(id);
		} else if !w.ed.grab_bar(ev.position) {
			let at = w.ed.place_at(ev.position, window).and_then(|at| w.own_line(at));
			w.held = w.ed.nearest_place(ev.position, window).map(|at| (w.nearest_line(at), false));
			self.jot.plugins.window_event(WinEvent { n: Some(ev.click_count as i64), at, ..WinEvent::new(id, "click") });
		}
		self.after_input(window, cx);
	}

	// `over`: nothing else is in front of the window there
	fn window_mouse_move(&mut self, id: u64, ev: &MouseMoveEvent, over: bool, window: &mut Window, cx: &mut Context<Self>) {
		let pressed = ev.pressed_button == Some(MouseButton::Left);
		let Some(w) = self.jot.plugins.window(id) else { return };
		if w.ed.mouse_move(ev.position, pressed, window) {
			cx.notify();
		}
		if w.held.is_some() {
			if pressed { self.window_drag(id, ev.position, window, cx) } else { self.window_release(id, cx) }     // it was released where Jot could not see it
			return;
		}
		// told once for each line
		let at = w.ed.place_at(ev.position, window).and_then(|at| w.own_line(at)).filter(|_| over && !w.input && !pressed);
		if at.map(|a| a.0) != w.hover {
			w.hover = at.map(|a| a.0);
			if at.is_some() {
				self.jot.plugins.window_event(WinEvent { at, ..WinEvent::new(id, "hover") });
				cx.notify();
			}
		}
	}

	// The button that went down in the window is held, wherever the pointer is now. Told once for each place.
	fn window_drag(&mut self, id: u64, p: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
		let Some(w) = self.jot.plugins.window(id) else { return };
		let at = w.ed.nearest_place(p, window).map(|at| w.nearest_line(at));
		if at.is_some() && at != w.held.map(|h| h.0) {
			w.held = at.map(|at| (at, true));
			self.jot.plugins.window_event(WinEvent { at, ..WinEvent::new(id, "drag") });
			cx.notify();
		}
	}

	// The end of a drag. After a click without one there is nothing to tell: a plugin that waits for the next click would
	// take it for that.
	fn window_release(&mut self, id: u64, cx: &mut Context<Self>) {
		if let Some((at, true)) = self.jot.plugins.window(id).and_then(|w| w.held.take()) {
			self.jot.plugins.window_event(WinEvent { at: Some(at), ..WinEvent::new(id, "release") });
			cx.notify();
		}
	}

	fn window_wheel(&mut self, id: u64, ev: &ScrollEvent, cx: &mut Context<Self>) {
		let row = (self.jot.font_px * 1.2).round();
		let (dx, dy) = wheel_delta(ev, row);
		let Some(w) = self.jot.plugins.window(id) else { return };
		w.ed.scroll_by(dx, dy);            // a text that is longer than the window
		w.wheel_rest -= dy / row;
		let lines = w.wheel_rest.trunc();
		w.wheel_rest -= lines;
		if lines != 0.0 {
			self.jot.plugins.window_event(WinEvent { n: Some(lines as i64), ..WinEvent::new(id, "wheel") });
		}
		cx.notify();
	}
}

struct WindowArea {
	view: Entity<JotView>,
	id: u64,
}

impl Element for WindowArea {
	type RequestLayoutState = ();
	type PrepaintState = (Hitbox, Vec<Paint>);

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
		let now = cx.background_executor().now();
		let paint = self.view.update(cx, |this, _| {
			let j = &mut this.jot;
			let focused = j.window_keyboard() == Some(self.id);
			let file = j.plugins.window(self.id).and_then(|w| w.file.as_ref()).map(|f| f.to_string_lossy().into_owned());
			let grammar = file.as_ref().and_then(|f| j.grammar_for(f));
			let mut style = j.style(false);
			(style.wrap, style.scrolloff, style.search_count, style.found) = (false, 0, None, None);
			let (pairs, autoindent, indent) = (std::mem::take(&mut style.pairs), j.autoindent, j.indent);
			style.line_numbers = file.is_some();
			let palette = j.syntax_on.then_some(j.theme.syntax);
			let colors = j.plugins.window(self.id).map(|w| w.colors).unwrap_or_default();
			let selected;
			[style.background, style.font, _, _, selected] = j.theme.window_colors(&colors);
			let Some(w) = j.plugins.window(self.id) else { return Vec::new() };
			style.one_line = w.input && !w.multiline;
			if w.multiline {
				(style.wrap, style.pairs, w.ed.autoindent, w.ed.indent) = (true, pairs, autoindent, indent);
			}
			w.ed.set_grammar(grammar);
			w.ed.syntax_palette = palette;
			w.ed.cursorline = w.selected.map(|_| selected);
			let input = w.input;
			w.ed.show(bounds, &style, None, focused && input, now, &this.wake, window)
		});
		(window.insert_hitbox(bounds, HitboxBehavior::Normal), paint)
	}

	fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), (hitbox, list): &mut Self::PrepaintState, window: &mut Window, cx: &mut App) {
		let id = self.id;
		let (focus, active, input) = self.view.update(cx, |this, _| {
			(this.focus.clone(), this.jot.window_keyboard() == Some(id), this.jot.plugins.window(id).is_some_and(|w| w.input))
		});
		if active {
			window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);
		}
		if input {
			window.set_cursor_style(CursorStyle::IBeam, hitbox);
		}
		window.with_content_mask(Some(ContentMask { bounds }), |window| paint_all(list, window, cx));

		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &MouseDownEvent, window, cx| {
			if ev.button == MouseButton::Left && hit.is_hovered(window) {
				focus.focus(window, cx);
				this.window_mouse_down(id, ev, window, cx);
			}
		});
		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &MouseMoveEvent, window, cx| {
			let over = hit.is_hovered(window);
			this.window_mouse_move(id, ev, over, window, cx);
		});
		on_mouse(&self.view, window, move |this, ev: &MouseUpEvent, _, cx| {
			if ev.button == MouseButton::Left && let Some(w) = this.jot.plugins.window(id) {
				w.ed.mouse_up();
				this.window_release(id, cx);
				cx.notify();
			}
		});
		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &ScrollEvent, window, cx| {
			if hit.should_handle_scroll(window) {
				this.window_wheel(id, ev, cx);
			}
		});
	}
}
