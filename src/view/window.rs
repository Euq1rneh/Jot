// How the windows of plugins (plugins/windows.rs) are drawn, and how keys and the mouse get to them.

use super::*;
use crate::plugins::windows::{Border, Place, Side, TitlePos, WinEvent};

const PAD: f32 = 5.0;        // the editor starts its text this far from the left

impl JotView {
	// Over everything but the status and the command bar, which start at `bottom`. While a call of a plugin has the keyboard,
	// a layer behind its windows keeps the mouse from the rest of Jot. Those with a side are beside the text, which is
	// between `beside`; the second result is how much room they take from it, left and right.
	pub fn render_windows(&mut self, width: f32, bottom: f32, beside: (f32, f32), cell: (f32, f32), cx: &mut Context<Self>) -> (Vec<gpui::AnyElement>, (f32, f32)) {
		let size = ((width / cell.0 + 0.05) as usize, (bottom.max(0.0) / cell.1 + 0.05) as usize);
		let height = (beside.1 - beside.0).max(0.0);
		if self.jot.plugins.set_size(size, (height / cell.1 + 0.05) as usize) {
			self.wake.now();
		}
		let mut out = Vec::new();
		let t = &self.jot.theme;
		// a strip for each of them, the first one at the edge: the window, and from where on its cells count
		let mut strips: Vec<(u64, (f32, f32))> = Vec::new();
		let (mut room_left, mut room_right) = (0.0, 0.0);
		for w in &self.jot.plugins.windows.list {
			let Some(side) = w.side else { continue };
			let p = self.jot.plugins.place(w);
			let bare = self.jot.plugins.border(w) == Border::None;
			let strip = (p.padding[3] + p.cols + p.padding[1] + if bare { 0 } else { 2 }) as f32 * cell.0 + if bare { 2.0 * PAD } else { 0.0 };
			let x = if side == Side::Left { room_left } else { width - room_right - strip };
			*(if side == Side::Left { &mut room_left } else { &mut room_right }) += strip;
			let [background, _, line, ..] = t.window_colors(&w.colors);
			out.push(div().absolute().left(px(x)).top(px(beside.0)).w(px(strip)).h(px(height)).occlude()
				.bg(if bare { background } else { t.background })
				.when(bare, |d| d.border_color(line).map(|d| if side == Side::Left { d.border_r_1() } else { d.border_l_1() }))
				.into_any_element());
			strips.push((w.id, (x + if bare { PAD } else { 0.0 }, beside.0)));
		}
		// what stays open is behind the layer
		let modal = self.jot.window_keyboard().is_some_and(|id| !self.jot.plugins.is_kept(id));
		let (kept, others): (Vec<_>, Vec<_>) = self.jot.plugins.windows.list.iter().partition(|w| w.keep);
		let (beside_text, over): (Vec<_>, Vec<_>) = kept.into_iter().partition(|w| self.jot.plugins.beside(w).is_some());
		let first = beside_text.len() + over.len();
		let all: Vec<_> = beside_text.into_iter().chain(over).chain(others).collect();
		let layer = |cx: &mut Context<Self>| {
			div().debug_selector(|| "outside".into()).absolute().inset_0().occlude()
				.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
					this.jot.plugins.window_event(WinEvent::new(0, "outside"));
					cx.notify();
				})).into_any_element()
		};
		for (i, w) in all.iter().enumerate() {
			if modal && i == first {
				out.push(layer(cx));
			}
			let id = w.id;
			let Place { x, y, cols, rows, padding } = self.jot.plugins.place(w);
			let (dx, dy) = self.jot.plugins.beside(w).and_then(|id| strips.iter().find(|s| s.0 == id)).map_or((0.0, 0.0), |s| s.1);
			let [top, right, bottom, left] = padding.map(|n| n as f32);
			let (top, right, bottom, left) = (top * cell.1, right * cell.0, bottom * cell.1, left * cell.0);
			let (x, y, cols, rows) = (x as f32 * cell.0 + dx, y as f32 * cell.1 + dy, cols as f32 * cell.0, rows as f32 * cell.1);
			let border = self.jot.plugins.border(w);
			let [background, _, border_color, title_color, _] = t.window_colors(&w.colors);
			let titled = !w.title.is_empty() && border != Border::None;
			let footed = !w.footer.is_empty() && border != Border::None;
			// between the text and the edge, and the line at the edge: the children start inside of that
			let (side, above, below) = match border {
				Border::None => (PAD, 0.0, 0.0),
				Border::Solid => ((cell.0 - 1.0).max(PAD + 1.0), if titled { cell.1 } else { cell.1 / 2.0 }, if footed { cell.1 } else { cell.1 / 2.0 }),
				_ => ((cell.0 - 1.0).max(PAD + 1.0), cell.1 / 2.0, cell.1 / 2.0),
			};
			// `all`: with the second line of a double one
			let (line, all) = match border {
				Border::None | Border::Solid => (0.0, 0.0),
				Border::Bold => (2.0, 2.0),
				Border::Double => (1.0, 3.0),
				_ => (1.0, 1.0),
			};
			// The title and the footer interrupt the line. What is outside of the line is not in the window, so there it has the color of what
			// is behind: the window that this one is in, or the text.
			let behind = w.parent.and_then(|p| self.jot.plugins.windows.list.iter().find(|w| w.id == p)).map_or(t.background, |p| t.window_colors(&p.colors)[0]);
			let over = if border == Border::Solid { 0.0 } else { (cell.1 - all) / 2.0 };
			out.push(div().absolute().left(px(x - left - side)).top(px(y - top - above)).w(px(left + cols + right + 2.0 * side)).h(px(above + top + rows + bottom + below)).occlude()
				.bg(background).border(px(line)).border_color(border_color).when(border == Border::Rounded, |d| d.rounded(px(5.0))).text_size(px(self.jot.font_px)).line_height(px(cell.1))
				.when(border == Border::Double, |d| d.child(div().absolute().inset(px(1.0)).border_1().border_color(border_color)))
				// inside of the border, which is where the children start; the right edge gets a hair more for rounding
				.child(div().absolute().left(px(left + side - line - PAD)).top(px(above + top - line)).w(px(cols + PAD + 1.0)).h(px(rows))
					.debug_selector(move || format!("window{id}"))
					.child(WindowArea { view: cx.entity(), id }))
				.into_any_element());
			let title = titled.then(|| ("title", &w.title, w.title_pos, y - top - above - over, (0.0, over)));
			let footer = footed.then(|| ("footer", &w.footer, w.footer_pos, y + rows + bottom + below + over - cell.1, (cell.1 - over, over)));
			// `outer`: the part of the row that is outside of the line, from its top
			for (name, text, pos, row, outer) in title.into_iter().chain(footer) {
				// Beside the box and not in it: gpui draws a border after the children, so it would run through the text.
				out.push(div().absolute().left(px(x - left)).top(px(row)).w(px(left + cols + right)).h(px(cell.1)).flex()
					.text_size(px(self.jot.font_px)).line_height(px(cell.1))
					.map(|d| match pos {
						TitlePos::Left => d.justify_start(),
						TitlePos::Center => d.justify_center(),
						TitlePos::Right => d.justify_end(),
					})
					.child(div().relative().max_w_full().h_full().px(px(cell.0 / 2.0)).overflow_hidden().whitespace_nowrap().text_color(title_color)
						.debug_selector(move || format!("{name}{id}"))
						.child(div().absolute().inset_0().bg(background))
						.child(div().absolute().left_0().right_0().top(px(outer.0)).h(px(outer.1)).bg(behind))
						.child(div().relative().child(text.clone())))
					.into_any_element());
			}
		}
		if modal && first == all.len() {
			out.push(layer(cx));             // the plugin has closed its windows, but not ended
		}
		(out, (room_left, room_right))
	}

	// False: it is text, and comes back through replace_text_in_range.
	pub fn window_key(&mut self, id: u64, key: &str, m: Modifiers, cx: &mut Context<Self>) -> bool {
		self.jot.pending.clear();
		if key == "escape" && m == Modifiers::shift() {
			self.jot.close_windows();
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
			let ev = match key {
				"copy" => Some(Event::Copy),
				"cut" => Some(Event::Cut),
				"c" | "insert" if cmd => Some(Event::Copy),
				"x" if cmd => Some(Event::Cut),
				"delete" if m.shift && !cmd => Some(Event::Cut),
				"v" if cmd => return self.paste(cx),
				"paste" => return self.paste(cx),
				"insert" if m.shift => return self.paste(cx),
				"left" | "right" | "home" | "end" | "backspace" | "delete" => Some(Event::Key(key.to_owned(), m)),
				"a" | "z" | "y" if cmd => Some(Event::Key(key.to_owned(), m)),
				// Tab and Ctrl+Enter are left for the plugin: to go to its next window, and to say that the text is done
				"up" | "down" | "pageup" | "pagedown" if multiline => Some(Event::Key(key.to_owned(), m)),
				"enter" if multiline && (!m.modified() || m == Modifiers::shift()) => Some(Event::Key(key.to_owned(), m)),
				"d" if multiline && cmd => Some(Event::Key(key.to_owned(), m)),
				_ => None,
			};
			if let Some(ev) = ev {
				self.window_input(id, ev, cx);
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
		let ev = match ev {
			Event::Paste(t) if !w.multiline => Event::Paste(t.trim_end_matches(['\n', '\r']).replace("\r\n", " ").replace(['\n', '\r'], " ")),
			ev => ev,
		};
		let mut copied = None;
		w.ed.handle_event(&ev, &mut copied);
		w.ed.comp_request = None;
		if std::mem::take(&mut w.ed.changed) {
			let text = w.text();
			self.jot.plugins.window_event(WinEvent { text: Some(text), ..WinEvent::new(id, "text") });
		}
		if let Some(text) = copied {
			cx.write_to_clipboard(ClipboardItem::new_string(text));
		}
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
		let mut style = Style::default();
		style.size = size(relative(1.0).into(), relative(1.0).into());
		(window.request_layout(style, [], cx), ())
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

		let (view, hit) = (self.view.clone(), hitbox.clone());
		window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
			if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left || !hit.is_hovered(window) {
				return;
			}
			view.update(cx, |this, cx| {
				focus.focus(window, cx);
				if this.jot.go_to_window(id) && this.jot.mode == Mode::Command {
					this.jot.set_mode(Mode::Edit);        // the keyboard goes where the click went
				}
				let Some(w) = this.jot.plugins.window(id) else { return };
				if w.input {
					w.ed.mouse_down(ev.position, ev.click_count, ev.modifiers, window);
					this.jot.plugins.click_input(id);
				} else if !w.ed.grab_bar(ev.position) {
					let at = w.ed.place_at(ev.position, window).and_then(|at| w.own_line(at));
					this.jot.plugins.window_event(WinEvent { n: Some(ev.click_count as i64), at, ..WinEvent::new(id, "click") });
				}
				this.after_input(window, cx);
			});
		});
		let (view, hit) = (self.view.clone(), hitbox.clone());
		window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
			if phase != DispatchPhase::Bubble {
				return;
			}
			let (pressed, over) = (ev.pressed_button == Some(MouseButton::Left), hit.is_hovered(window));
			view.update(cx, |this, cx| {
				let Some(w) = this.jot.plugins.window(id) else { return };
				if w.ed.mouse_move(ev.position, pressed, window) {
					cx.notify();
				}
				// told once for each line
				let at = w.ed.place_at(ev.position, window).and_then(|at| w.own_line(at)).filter(|_| over && !w.input && !pressed);
				if at.map(|a| a.0) != w.hover {
					w.hover = at.map(|a| a.0);
					if at.is_some() {
						this.jot.plugins.window_event(WinEvent { at, ..WinEvent::new(id, "hover") });
						cx.notify();
					}
				}
			});
		});
		let view = self.view.clone();
		window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
			if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
				view.update(cx, |this, cx| {
					if let Some(w) = this.jot.plugins.window(id) {
						w.ed.mouse_up();
						cx.notify();
					}
				});
			}
		});
		let (view, hit) = (self.view.clone(), hitbox.clone());
		window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
			if phase != DispatchPhase::Bubble || !hit.should_handle_scroll(window) {
				return;
			}
			view.update(cx, |this, cx| {
				let row = (this.jot.font_px * 1.2).round();
				let d = ev.delta.pixel_delta(px(row));
				let (mut dx, mut dy) = (f32::from(d.x), f32::from(d.y));
				if ev.modifiers.shift && dx == 0.0 {
					(dx, dy) = (dy, 0.0);
				}
				let Some(w) = this.jot.plugins.window(id) else { return };
				w.ed.scroll_by(dx, dy);            // a text that is longer than the window
				w.wheel_rest -= dy / row;
				let lines = w.wheel_rest.trunc();
				w.wheel_rest -= lines;
				if lines != 0.0 {
					this.jot.plugins.window_event(WinEvent { n: Some(lines as i64), ..WinEvent::new(id, "wheel") });
				}
				cx.notify();
			});
		});
	}
}
