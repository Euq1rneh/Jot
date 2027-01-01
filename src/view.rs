// The window. Everything gpui knows about is in this file: the layout, the drawing of the bars, and the way keys, typed
// text and the mouse reach Jot. Jot itself (main.rs) and the Editor (editor.rs) are plain structs.
//
//   JotView             the one gpui view, it owns Jot
//     render            lays the window out, top to bottom: tabs, text, status bar, command bar
//     begin_frame       what has to happen before a frame is drawn: results of other threads, timers, settings
//     key               a key press; false = it is text, which comes back through replace_text_in_range
//     replace_text_in_range   typed text (and what an input method made)
//     after_input       what the editor asked for while it handled input
//   TextArea            the gpui element that draws an Editor: the text, or (bar) the command bar
//   TerminalArea        the one that draws a terminal in the panel below the text (view/terminal.rs)
//
// There is one focus handle: the mode decides whether the text or the command bar gets the keyboard.
// gpui draws a frame only after cx.notify(). Another thread asks for one through Wake.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::net::TcpListener;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
	AnyWindowHandle, App, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, DispatchPhase, Div, ElementId, ElementInputHandler, Entity, EntityInputHandler,
	FocusHandle, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, KeyDownEvent, Keystroke, LayoutId, Modifiers, MouseButton, MouseDownEvent,
	MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollHandle, ScrollEvent, Style, Task, TitlebarOptions, UTF16Selection,
	Window, WindowOptions, div, px, relative, size,
};

use crate::buffer::Buffer;
use crate::editor::{self, Editor, EditorStyle, Event, Paint};
use crate::wake::Wake;
use crate::{Error, Jot, LANGUAGES_DIR_NAME, Message, Mode, WHEEL_GAIN, instance, is_page, key_label};

mod drag;
mod external;
mod placement;
mod terminal;
mod window;
use placement::Placement;
use terminal::{Held, TerminalArea};

pub const DEFAULT_FONT: &str = "Hack";      // comes with Jot, so it looks the same everywhere
const HACK: &[u8] = include_bytes!("../assets/Hack-Regular.ttf");

enum Typed {
	Key(String, Modifiers),
	Text(String),
}

pub struct JotView {
	pub jot: Jot,
	bar: Editor,                             // edits the text of the command bar (jot.cmd)
	focus: FocusHandle,
	wake: Wake,
	alarm: Option<(Instant, Task<()>)>,      // the next frame somebody asked for with Wake::after
	tabs: ScrollHandle,
	held: Option<Held>,                      // the mouse button that is down in a terminal
	resizing: Option<f32>,                   // the edge of the panel is being dragged: where its bottom is
	typed: VecDeque<Typed>,                  // what was typed while a plugin made Jot stand still
	in_chord: bool,                          // the last key that went down was a step of a chord
	placement: Rc<RefCell<Option<Placement>>>,   // where the window is, for the next start
	wheel_rest: f32,                         // the part of a line the wheel has moved over a terminal
	drag: Option<drag::Drag>,                // the window of a plugin that the user moves or resizes
	main: AnyWindowHandle,                   // Jot's own window: those of plugins can be outside of it (view/external.rs)
	has_keys: bool,                          // the keyboard is for something in that one
}

// Open the window and run until it is closed. `server` receives the files of Jots that are started later.
pub fn open(mut jot: Jot, server: Option<(TcpListener, String)>) {
	gpui_platform::application().run(move |cx: &mut App| {
		let (placement, config) = (Rc::<RefCell<Option<Placement>>>::default(), jot.config_dir.clone());
		let (window_bounds, display_id) = placement::load(&config, cx);
		let last = placement.clone();
		cx.on_window_closed(move |cx, _| {
			if cx.windows().iter().any(|w| w.downcast::<JotView>().is_some()) {
				return;              // it was one of a plugin
			}
			if let Some(p) = &*last.borrow() {
				p.save(&config);
			}
			cx.quit();
		}).detach();
		let options = WindowOptions {
			window_bounds: Some(window_bounds),
			display_id,
			window_min_size: Some(size(px(placement::MIN_SIZE.0), px(placement::MIN_SIZE.1))),
			titlebar: Some(TitlebarOptions { title: Some("JoR".into()), ..Default::default() }),
			app_id: Some("jot".to_owned()),
			icon: icon(),
			..Default::default()
		};
		let opened = cx.open_window(options, move |window, cx| {
			cx.new(|cx| {
				let (wake, asked) = Wake::new();
				if let Some((listener, token)) = server {
					let (tx, rx) = std::sync::mpsc::channel();
					let wake = wake.clone();
					let (arrived, asked) = async_channel::unbounded();
					instance::serve(listener, token, tx, move || {
						wake.now();
						let _ = arrived.try_send(());
					});
					jot.inbox = Some(rx);
					// not left to the frame that opens the files: a minimized window draws none, so it would never come back
					cx.spawn_in(window, async move |_, cx| {
						while asked.recv().await.is_ok() {
							let _ = cx.update(|window, _| window.activate_window());   //  Windows may only flash the taskbar button instead
						}
					}).detach();
				}
				let mut view = JotView::new(jot, wake, asked, window, cx);
				view.placement = placement;
				view
			})
		});
		cx.spawn(async move |_| {
			if let Err(e) = opened.await {
				eprintln!("could not open a window: {e:#}");
				std::process::exit(1);
			}
		}).detach();
		cx.activate(true);
	});
}

// X11 only: Windows takes the icon from the program's resources (build.rs), macOS and Wayland from the installed app
#[cfg(target_os = "linux")]
fn icon() -> Option<std::sync::Arc<image::RgbaImage>> {
	let png = image::load_from_memory(include_bytes!("../assets/jot_icon.png"));
	Some(std::sync::Arc::new(png.expect("Failed to load icon").into_rgba8()))
}

#[cfg(not(target_os = "linux"))]
fn icon<T>() -> Option<T> {
	None
}

// The name a font file is asked for by. It is in the file, not in the file's name.
fn family_of(font: &[u8]) -> Option<String> {
	let face = ttf_parser::Face::parse(font, 0).ok()?;
	let name = |id: u16| face.names().into_iter().filter(|n| n.name_id == id).find_map(|n| n.to_string());
	name(ttf_parser::name_id::TYPOGRAPHIC_FAMILY).or_else(|| name(ttf_parser::name_id::FAMILY))
}

impl Jot {
	fn grammar_for(&mut self, file: &str) -> Option<std::sync::Arc<crate::syntax::Grammar>> {
		let allowed = self.syntax_on && !file.ends_with('/') && (self.syntax_only.is_empty()
			|| self.registry.name_for(file).is_some_and(|n| self.syntax_only.contains(&n.to_lowercase())));
		if allowed { self.registry.for_path(file, &self.wake) } else { None }
	}

	// everything the editor needs to know from the settings, before it is laid out
	fn prepare_editor(&mut self) {
		self.registry.refresh(&self.config_dir.join(LANGUAGES_DIR_NAME), &self.wake);   // packs dropped in while running show up
		let grammar = self.grammar_for(&self.filename.clone());
		self.ed.set_grammar(grammar);
		self.ed.syntax_palette = self.syntax_on.then_some(self.theme.syntax);
		if self.mode == Mode::Edit && let Some(e) = self.registry.errors.pop() {      // not over a command that is being typed
			self.cmd = format!("E: syntax: {e}");
		}
		self.ed.conceal = is_page(&self.filename);        // the links and anchors are drawn without their markup
		self.ed.reveal_caret_line = self.mode == Mode::Command;
		self.ed.link_color = self.theme.link;
		self.ed.autoindent = self.autoindent;
		self.ed.indent = self.indent;
		self.ed.blocks = crate::blocks::of(&self.filename);
		self.ed.cursorline = self.cursorline.then_some(self.theme.cursorline);
		self.ed.match_color = self.matchbracket.then_some(self.theme.matchbracket);
		self.ed.diag_colors = self.lsp_on.then_some(self.theme.diag);
		self.ed.popup_colors = self.theme.popup;
		self.ed.diag_float = self.lsp_on;
		self.ed.match_pairs = self.pairs.iter().filter(|p| p.0 != p.1).copied().collect();
		self.ed.relative_range = self.relative_range;
		self.ed.relative = self.relative.then_some(self.line_numbers);   // both on = hybrid
	}

	// what the editor did or asked for since the last call
	fn take_requests(&mut self) {
		if std::mem::take(&mut self.ed.changed) {
			self.cancel_search();   // its positions belong to the old text
			self.dirty = true;
			self.swap_stale = true;
		}
		if let Some(manual) = self.ed.comp_request.take() {
			self.lsp_complete(manual);
		}
		if let Some(i) = self.ed.picked.take() {
			self.act(i);
		}
		if let Some(target) = self.ed.link_request.take() {
			self.follow(&target);
		}
	}

	fn style(&self, bar: bool) -> EditorStyle {
		EditorStyle {
			family: self.font_family.clone(),
			ligatures: self.ligatures,
			background: if bar { self.theme.cbackground } else { self.theme.background },
			font: self.theme.font,
			caret: self.theme.caret,
			selection: self.theme.selection,
			search: self.theme.search,
			block_caret: self.block_caret,
			line_numbers: !bar && (self.line_numbers || self.relative),
			wrap: !bar && self.wrap,
			pairs: if self.autopair && !bar { self.pairs.clone() } else { Vec::new() },
			font_px: if bar { self.cmd_font_px } else { self.font_px },
			one_line: bar,
			scrolloff: if bar { 0 } else { self.scrolloff },
			search_count: self.hl_count,
			search_forward: if self.preview().is_some() { self.cmd.starts_with('/') } else { self.search_fwd },
			found: self.inc.as_ref().filter(|_| !bar).and_then(|i| i.found).map(|(a, b, _)| (a, b)),
		}
	}

	// :set font: the file is read here, because only the window knows gpui's text system
	fn load_font(&mut self, cx: &App) {
		let Some(file) = self.font_file.take() else { return };
		let loaded = fs::read(&file).ok().and_then(|data| {
			let family = family_of(&data)?;
			cx.text_system().add_fonts(vec![Cow::Owned(data)]).ok()?;
			Some(family)
		});
		match loaded {
			Some(family) => self.font_family = family.into(),
			None => self.error_log(Error::CannotOpen(file.display().to_string())),
		}
	}

	fn wheel_zoom(&mut self, dy: f32) {
		self.font_px = (self.font_px * (dy / 200.0).exp().powf(WHEEL_GAIN)).clamp(8.0, 72.0);
	}

	fn text_wheel(&mut self, ev: &ScrollEvent) {
		let row = (self.font_px * 1.2).round();
		if editor::command(&ev.modifiers) {
			return self.wheel_zoom(f32::from(ev.delta.pixel_delta(px(row)).y));
		}
		let (dx, dy) = wheel_delta(ev, row);
		self.ed.scroll_by(dx, dy);
	}

	// what :map says about a key: the shortcut it is, or the chord it goes on with (after the steps in `pending`).
	// Shift and Alt that a shortcut does not ask for are ignored
	fn shortcut(&self, key: &str, m: Modifiers) -> Option<(Vec<Keystroke>, String)> {
		self.keymap.iter().find(|(steps, _)| steps.strip_prefix(&self.pending[..]).and_then(|rest| rest.first()).is_some_and(|k| {
			let w = k.modifiers;
			k.key == key && w.control == m.control && w.platform == m.platform && (m.shift || !w.shift) && (m.alt || !w.alt)
		})).cloned()
	}

	// The steps of a chord, and the shortcuts for the modes (:mode). A key that does not go on with the chord ends it, and
	// does nothing else. Returns false if the key is something else.
	fn chord_key(&mut self, key: &str, m: Modifiers) -> bool {
		let hit = self.shortcut(key, m);
		let step = self.pending.len() + 1;
		let waiting = !std::mem::take(&mut self.pending).is_empty();
		match hit {
			Some((mut steps, _)) if steps.len() > step => {
				steps.truncate(step);
				self.pending = steps;
			}
			Some((_, text)) if waiting || text.starts_with(":mode ") => self.apply_key(&text),
			_ => return waiting,
		}
		true
	}

	// The keys that work in the text, in the command bar and in a kept window of a plugin (`in_window`): the zoom, the
	// next buffer or terminal, the next match, and the shortcuts of :map.
	fn shortcut_key(&mut self, key: &str, m: Modifiers, in_window: bool) -> bool {
		if editor::command(&m) && !m.alt {
			match key {
				"=" | "+" => { self.zoom(1.0); return true; }
				"-" => { self.zoom(-1.0); return true; }
				"0" => { self.font_px = 16.0; return true; }
				_ => {}
			}
		}
		// Ctrl+Tab / Ctrl+Shift+Tab: next / previous buffer
		if key == "tab" && m.control {
			if self.mode == Mode::Edit && self.panel.focused().is_some() {
				self.panel.cycle(!m.shift);          // in the panel: next / previous terminal
			} else if self.docs.len() > 1 {
				self.set_mode(Mode::Edit);
				self.buffer_step(if m.shift { -1 } else { 1 });
			}
			return true;
		}
		// F3 repeats the search (n), Shift+F3 reverses it (N)
		if key == "f3" && !in_window && !m.control && !m.alt && !m.platform {
			let typed = self.typed();
			self.search_again(!m.shift);
			self.keep_typed(typed);
			return true;
		}
		// the shortcuts of :map (they win over the built-in ones)
		if let Some((_, text)) = self.shortcut(key, m) && (!in_window || !changes_lines(&text)) {
			self.apply_key(&text);
			return true;
		}
		false
	}

	// Esc stops or closes something. It does not switch modes: that is what the :mode shortcuts are for.
	pub fn escape(&mut self) {
		let in_text = self.mode == Mode::Edit && self.term().is_none();
		if self.question().is_some() {
			self.set_mode(Mode::Edit);
		} else if self.inc.is_some() {
			self.cmd.clear();
			self.hist_pos = None;
			self.cmd_edited();          // with nothing typed the text goes back to where it was
		} else if self.search_job.is_some() {
			self.cancel_search();
			let typed = self.typed();
			self.message_log(Message::SearchCancelled);
			self.keep_typed(typed);
		} else if self.shell_job.is_some() {
			self.cancel_shell();
			let typed = self.typed();
			self.cmd = "command stopped".to_owned();
			self.keep_typed(typed);
		} else if in_text && (self.ed.close_completion() || self.ed.end_snippet()) {
			// the first Esc closes the completion list, the next one gives up the placeholders
		} else if in_text && !self.ed.extra.is_empty() {
			self.ed.extra.clear();
		} else if in_text && self.in_folder() {
			self.leave_folder();
		}
	}

	// the text of the command bar is not what it was
	fn cmd_edited(&mut self) {
		self.hits.clear();        // looked up again at the next Tab
		self.hit_i = None;
		self.show_hits = false;
		if self.question().is_some() {
			return;               // it is an answer, not a command
		}
		// typing /pattern or ?pattern: compile it for the live highlight (errors are only shown on Enter)
		self.preview_re = self.cmd.strip_prefix(['/', '?'])
			.filter(|p| !p.is_empty())
			.and_then(|p| self.compile_search(p).ok());
		self.inc_typed();
	}

	// Enter in the command bar
	pub fn enter(&mut self) {
		let line = std::mem::take(&mut self.cmd);
		self.hist_pos = None;
		if self.question().is_some() {
			self.answer(Some(line));
			return self.set_mode(Mode::Edit);
		}
		//  kept in memory only (lost on exit), at most 100, no consecutive duplicates
		if !line.trim().is_empty() && self.history.last() != Some(&line) {
			self.history.push(line.clone());
			if self.history.len() > 100 {
				self.history.remove(0);
			}
		}
		self.run(&line);
	}
}

impl JotView {
	pub fn new(mut jot: Jot, wake: Wake, asked: async_channel::Receiver<Duration>, window: &mut Window, cx: &mut Context<Self>) -> Self {
		if let Err(e) = cx.text_system().add_fonts(vec![Cow::Borrowed(HACK)]) {
			eprintln!("could not load the built-in font: {e:#}");
		}
		let focus = cx.focus_handle();
		focus.focus(window, cx);
		cx.spawn(async move |this, cx| {
			while let Ok(wait) = asked.recv().await {
				if this.update(cx, |this, cx| this.draw_after(wait, cx)).is_err() {
					break;
				}
			}
		}).detach();
		let this = cx.weak_entity();
		window.on_window_should_close(cx, move |_, cx| {
			this.update(cx, |this, cx| {
				let j = &mut this.jot;
				j.take_requests();
				j.poll_save(true);
				if j.any_dirty() && !j.close {
					j.set_mode(Mode::Edit);          // the message must be seen now, also when a command is being typed
					j.message_log(Message::UnsavedProgress);
				} else {
					j.close = true;
					if j.may_close() {
						return true;
					}
				}
				cx.notify();                // when a plugin has something to do first, a later frame closes it (begin_frame)
				false
			}).unwrap_or(true)
		});
		cx.observe_window_activation(window, |this, window, cx| {
			if window.is_window_active() && this.keys_outside().is_some() {
				this.jot.focus_text();
				cx.notify();
			}
		}).detach();
		jot.wake = wake.clone();
		Self { jot, bar: Editor::new(), focus, wake, alarm: None, tabs: ScrollHandle::new(), held: None, resizing: None, typed: VecDeque::new(), in_chord: false, placement: Rc::default(), wheel_rest: 0.0, drag: None, main: window.window_handle(), has_keys: true }
	}

	// one alarm at a time, the earliest: every frame may ask again
	fn draw_after(&mut self, wait: Duration, cx: &mut Context<Self>) {
		if wait.is_zero() {
			return cx.notify();
		}
		let at = cx.background_executor().now() + wait;
		if self.alarm.as_ref().is_some_and(|(set, _)| *set <= at) {
			return;
		}
		let timer = cx.background_executor().timer(wait);
		let task = cx.spawn(async move |this, cx| {
			timer.await;
			let _ = this.update(cx, |this, cx| {
				this.alarm = None;
				cx.notify();
			});
		});
		self.alarm = Some((at, task));
	}

	// ---------------------------------------------------------------- frames

	fn begin_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		Placement::update(&mut self.placement.borrow_mut(), window, cx);
		self.tick(window, cx);
		let keys = self.keys_outside().is_none();
		if keys && !self.has_keys {
			window.activate_window();       // it was in a window outside of Jot
		}
		self.has_keys = keys;
	}

	// also for the frames of windows outside of Jot: a minimized Jot draws none
	fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		let j = &mut self.jot;
		j.take_requests();              // before the tutor's flags are cleared: edits to it never count
		if is_page(&j.filename) {
			j.dirty = false;            // edits to a page are never worth a warning, a swap file or an autosave
			j.swap_stale = false;
		}
		let typed = j.typed();
		let frozen = j.frozen();             // then nothing but terminals goes on
		if !frozen {
			j.open_incoming();
		}
		j.load_font(cx);
		if !frozen {
			j.poll_search();
			j.tick_saves(&self.wake);
		}
		j.ed.readonly = j.output_index() == Some(j.cur) || j.in_folder() || j.full.is_some();   // saved under a name, it is an ordinary file
		if !frozen {
			j.poll_shell(&self.wake);
		}
		if let Some(text) = j.poll_terminals() {
			cx.write_to_clipboard(ClipboardItem::new_string(text));
		}
		if !frozen {
			j.poll_lsp(&self.wake);
		}
		j.keep_typed(typed);
		j.poll_plugins();
		if let Some(text) = j.plugins.copied.take() {
			cx.write_to_clipboard(ClipboardItem::new_string(text));
		}
		if !j.frozen() {
			j.close_left_lists();
		}
		self.type_ahead(cx);
		self.close_if_asked(window, cx);
		let j = &mut self.jot;

		// the line count of a large file is done: replace the "still counting" message (unless something else is shown by now)
		if let Some(msg) = j.loading.clone() {
			if !j.ed.buf.scanning() {
				j.loading = None;
				if j.cmd == msg {
					j.message_log(Message::LoadedLarge { path: j.filename.clone(), lines: j.ed.buf.text_lines(), bytes: j.ed.buf.len_bytes() });
				}
			}
		}
		j.prepare_editor();
		j.take_requests();
		j.update_splash();
		self.sync_bar();
		self.open_external(window, cx);
	}

	// The command bar shows jot.cmd, whoever wrote it. The caret goes to its end while a command is typed; a message is
	// shown from its start. While Jot waits for the next step of a chord it says so instead, and jot.cmd stays as it is.
	fn sync_bar(&mut self) {
		let shown = if let Some(label) = self.jot.frozen_label() {
			label
		} else if self.jot.pending.is_empty() {
			self.jot.cmd.replace(['\n', '\r'], " ")
		} else {
			format!("{} was pressed. Waiting for next chord...", key_label(&self.jot.pending))
		};
		if self.bar.buf.slice_string(0, self.bar.buf.len_chars()) != shown {
			self.bar.load(Buffer::from_text(&shown));
			self.bar.close_completion();
			if self.jot.mode == Mode::Command {
				self.bar.jump_to(self.bar.buf.len_chars());
			}
		}
	}

	fn render_tabs(&self, row_h: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
		const LINE: f32 = 2.0;      // the strip's bottom edge, the same thickness as the text box's border
		let j = &self.jot;
		let t = &j.theme;
		let idle = t.tab.unwrap_or(t.cborder);
		let tab_h = row_h + 8.0;
		self.tabs.scroll_to_item(j.cur);        // tabs that do not fit are cut off, the current one is kept in view
		// The current tab has the text box's background and reaches down over the strip's bottom edge, so it flows into it.
		div().id("tabs").flex().flex_none().gap(px(2.0)).h(px(tab_h + LINE + 2.0)).pt(px(2.0)).px(px(2.0)).bg(t.border)
			.overflow_x_scroll().track_scroll(&self.tabs).text_size(px(j.status_font_px)).line_height(px(row_h))
			.children((0..j.docs.len()).map(|i| {
				// a folder's list has a fixed label: its name changes with every folder you go to (:ls and :b have the name)
				let name = if j.doc_path(i).ends_with('/') { "[Explorer]".to_owned() } else { j.doc_name(i) };
				let label = format!("{}{name}", if j.doc_dirty(i) { "+ " } else { "" });
				let tab = div().id(i).debug_selector(move || format!("tab{i}")).flex_none().px(px(10.0)).pt(px(4.0)).rounded_t(px(5.0)).child(label)
					.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
						this.jot.set_mode(Mode::Edit);
						this.jot.switch_to(i);
						this.after_input(window, cx);
					}));
				if i == j.cur {
					tab.h(px(tab_h + LINE)).bg(t.tabselected.unwrap_or(t.background)).text_color(t.font)
				} else {
					let hot = idle.blend(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 0.12 });
					tab.h(px(tab_h)).bg(idle).text_color(t.font.opacity(0.7)).hover(move |s| s.bg(hot))
				}
			}))
	}

	// each paragraph is centered as a block (so ASCII art keeps its shape), no colors or images inside it
	fn render_splash(&self, row_h: f32) -> Div {
		let j = &self.jot;
		let text = j.splash_text.replace("{version}", env!("CARGO_PKG_VERSION")).replace("{home}", j.home_dir.as_str());
		let lines: Vec<String> = text.lines().map(|l| l.trim_end().replace('\t', "    ")).collect();
		div().debug_selector(|| "splash".into()).absolute().inset_0().overflow_hidden().flex().flex_col().items_center().justify_center()
			.text_size(px(j.font_px)).line_height(px(row_h)).text_color(j.theme.splash)
			.children(lines.split_inclusive(|l| l.is_empty()).map(|para| {
				let indent = para.iter().filter(|l| !l.is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);   // blanks all its lines start with
				div().flex_none().children(para.iter().map(|l| div().h(px(row_h)).child(l.get(indent..).unwrap_or("").to_owned())))
			}))
	}

	// Vim's wildmenu: one row of candidates in place of the status bar. Path completion, or the :ls buffer list.
	fn render_wild_row(&mut self, hits: &[String], hit_i: Option<usize>, char_w: f32, width: f32) -> Div {
		const GAP: f32 = 12.0;
		let j = &mut self.jot;
		let room = width - 40.0;     // leave space for the < and > markers
		let widths: Vec<f32> = hits.iter().map(|h| h.chars().count() as f32 * char_w + GAP).collect();
		let sel = hit_i.unwrap_or(0).min(hits.len().saturating_sub(1));

		// scroll so the selected candidate is always visible
		if sel < j.wild_start {
			j.wild_start = sel;
		}
		while j.wild_start < sel && widths[j.wild_start..=sel].iter().sum::<f32>() > room {
			j.wild_start += 1;
		}

		// how many candidates fit starting from wild_start
		let start = j.wild_start;
		let mut end = start;
		let mut used = 0.0;
		while end < widths.len() && (end == start || used + widths[end] <= room) {
			used += widths[end];
			end += 1;
		}
		let selection = j.theme.selection;
		div().flex().gap(px(GAP))
			.when(start > 0, |d| d.child("<"))
			.children((start..end).map(|i| div().flex_none().when(Some(i) == hit_i, |d| d.bg(selection)).child(hits[i].clone())))
			.when(end < hits.len(), |d| d.child(">"))
	}

	fn render_status(&mut self, char_w: f32, width: f32) -> Div {
		if self.jot.show_ls {
			let j = &self.jot;
			let items: Vec<String> = (0..j.docs.len())
				.map(|i| format!("{} {}{}", i + 1, if j.doc_dirty(i) { "[+] " } else { "" }, j.doc_name(i)))
				.collect();
			let cur = Some(j.cur);
			return self.render_wild_row(&items, cur, char_w, width).px(px(7.0));
		}
		if self.jot.mode == Mode::Command && self.jot.show_hits && !self.jot.hits.is_empty() {
			let (hits, sel) = (self.jot.hits.clone(), self.jot.hit_i);
			return self.render_wild_row(&hits, sel, char_w, width).px(px(7.0));
		}
		let j = &self.jot;
		let (line, col) = j.ed.line_col_1based();
		let (label, bg) = match j.mode {
			Mode::Edit if j.window_keyboard().is_some_and(|id| j.plugins.is_kept(id)) => ("WINDOW", j.theme.modeedit),
			Mode::Edit if j.term().is_some() => ("TERMINAL", j.theme.modeedit),
			Mode::Edit => ("EDIT", j.theme.modeedit),
			Mode::Command => ("COMMAND", j.theme.modecommand),
		};
		// the name as it is shown: just the file name (the full path stays in self.filename)
		// of a folder the whole path: its list does not say where you are
		let mut name = if j.in_folder() { j.filename.clone() } else { j.doc_name(j.cur) };
		if j.ed.readonly && j.full.is_none() {
			name += " (read-only)";
		}
		if j.dirty {
			name += " [+]";
		}
		if j.docs.len() > 1 {
			name += &format!(" [{}/{}]", j.cur + 1, j.docs.len());
		}
		if let Some(p) = j.panel.focused() {
			name = p.title();
		}
		// problems of the language server: how many (the message of the one at the caret is in the box of the editor)
		let (errors, warnings) = j.ed.diag_counts();
		let counts = (errors + warnings > 0).then(|| (format!("E{errors} W{warnings}"), j.theme.diag[if errors > 0 { 0 } else { 1 }]));
		let boxed = |id: &'static str, text: String| div().debug_selector(|| id.to_owned()).flex_none().px(px(6.0)).py(px(1.0)).bg(bg).text_color(j.theme.modefont).child(text);
		// the mode in a colored label, the name right next to it; the position at the right end. Both touch the window's edge
		div().flex().gap(px(8.0)).items_center()
			.child(boxed("mode", format!("{label:^7}")))      // padded: the same width for every mode (the font is monospace)
			.child(div().flex_1().min_w_0().flex().gap(px(8.0)).overflow_hidden()
				.child(name)
				.children(counts.map(|(text, color)| div().text_color(color).child(text))))
			.children(j.term().is_none().then(|| boxed("position", format!("{:^9}", format!("{line}:{col}")))))      //  padded to 9 columns so the box keeps its size until a position gets longer than that
	}

	// ---------------------------------------------------------------- input

	// A plugin makes Jot stand still: Ctrl+C ends that, other keys come afterwards.
	fn frozen_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
		let (key, m) = (&ev.keystroke.key, Modifiers { function: false, ..ev.keystroke.modifiers });
		if key == "c" && m.control && !m.alt {
			self.typed.clear();
			self.in_chord = true;               // held down, it does not go on to copy something
			self.jot.interrupt();
			self.after_input(window, cx);
		} else if ev.prefer_character_input || !m.control && !m.alt && !m.platform && (key.chars().count() == 1 || key == "space") {
			return;                             // a character, it comes back through replace_text_in_range
		} else {
			self.typed.push_back(Typed::Key(key.clone(), m));
		}
		cx.stop_propagation();
	}

	fn type_ahead(&mut self, cx: &mut Context<Self>) {
		while !self.jot.frozen() && !self.jot.close && let Some(typed) = self.typed.pop_front() {
			match typed {
				Typed::Key(key, m) => { self.key(&key, m, cx); }
				Typed::Text(text) => self.send(Event::Text(text), cx),
			}
			self.jot.take_requests();
			self.wake.now();                    // a command may have left something to do
		}
	}

	fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
		if self.jot.frozen() {
			return self.frozen_key(ev, window, cx);
		}
		let waiting = !self.jot.pending.is_empty();
		if ev.is_held && self.in_chord {
			return cx.stop_propagation();       // a step that is held down is neither the next one nor text
		}
		self.in_chord = waiting;
		if ev.prefer_character_input && !waiting {
			return;                       // AltGr: Ctrl and Alt are down, but it types a character
		}
		let caret = (self.jot.ed.caret, self.jot.ed.anchor);
		let m = Modifiers { function: false, ..ev.keystroke.modifiers };
		if self.key(&ev.keystroke.key, m, cx) {
			self.in_chord |= !self.jot.pending.is_empty();
			cx.stop_propagation();        // else gpui types the character of the key as well
			self.moved(caret);
			self.after_input(window, cx);
		}
	}

	fn moved(&mut self, before: (usize, usize)) {
		if (self.jot.ed.caret, self.jot.ed.anchor) != before {
			self.jot.show_ls = false;   // the :ls row stays until you do something in the text
		}
	}

	fn key(&mut self, key: &str, m: Modifiers, cx: &mut Context<Self>) -> bool {
		// In a window that is kept Jot goes on beside it, so its shortcuts work there too, before the plugin gets the key.
		let window = self.jot.window_keyboard();
		if let Some(id) = window && (key == "escape" || !self.jot.plugins.is_kept(id)) {
			return self.window_key(id, key, m, cx);
		}
		// these go first: they work everywhere, on any key, also while a program runs
		if self.jot.chord_key(key, m) || self.panel_key(key, m) {
			return true;
		}
		if let Some(used) = self.terminal_key(key, m, cx) {
			return used;
		}
		if self.jot.shortcut_key(key, m, window.is_some()) {
			return true;
		}
		if let Some(id) = window {
			return self.window_key(id, key, m, cx);
		}
		if self.jot.mode == Mode::Command && self.command_key(key, m, cx) {
			return true;
		}
		let j = &mut self.jot;
		if !m.modified() {
			let in_list = j.mode == Mode::Edit && j.in_folder();
			match key {
				"escape" => { j.escape(); return true; }
				"enter" if in_list => { j.open_entry(); return true; }
				"backspace" | "-" if in_list => { j.folder_up(); return true; }
				_ => {}
			}
		}
		if self.clipboard_key(key, m, cx) {
			return true;
		}
		let named = matches!(key, "left" | "right" | "up" | "down" | "home" | "end" | "pageup" | "pagedown" | "enter" | "tab" | "backspace" | "delete");
		if !named && !m.control && !m.platform {
			return false;        // a character
		}
		self.send(Event::Key(key.to_owned(), m), cx);
		true
	}

	// The keys that the command bar has for itself. False: it is one that edits its text, or Esc.
	fn command_key(&mut self, key: &str, m: Modifiers, cx: &mut Context<Self>) -> bool {
		if !m.modified() && self.bar.completing() {
			match key {
				"escape" => { self.bar.close_completion(); return true; }
				"up" | "down" | "enter" | "tab" => { self.send(Event::Key(key.to_owned(), m), cx); return true; }
				_ => {}
			}
		}
		let j = &mut self.jot;
		let plain = !m.control && !m.alt && !m.platform;
		match key {
			"enter" => j.enter(),
			"tab" if plain => self.complete(!m.shift),
			// an answer to a question has no history
			"up" | "down" if plain => if j.question().is_none() && j.recall(key == "up") {
				j.cmd_edited();
			},
			_ => return false,
		}
		true
	}

	// copy, cut and paste, wherever the keyboard is
	fn clipboard_key(&mut self, key: &str, m: Modifiers, cx: &mut Context<Self>) -> bool {
		let cmd = editor::command(&m) && !m.alt;
		match key {
			"copy" => self.send(Event::Copy, cx),
			"cut" => self.send(Event::Cut, cx),
			"c" | "insert" if cmd => self.send(Event::Copy, cx),
			"x" if cmd => self.send(Event::Cut, cx),
			"delete" if m.shift && !cmd => self.send(Event::Cut, cx),
			"v" if cmd => return self.paste(cx),
			"paste" => return self.paste(cx),
			"insert" if m.shift => return self.paste(cx),
			_ => return false,
		}
		true
	}

	fn paste(&mut self, cx: &mut Context<Self>) -> bool {
		if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
			self.send(Event::Paste(text), cx);
		}
		true
	}

	// to the text, or to the command bar while a command is typed
	fn send(&mut self, ev: Event, cx: &mut Context<Self>) {
		if let Some(id) = self.jot.window_keyboard() {
			return self.window_input(id, ev, cx);
		}
		let mut copied = None;
		if self.jot.mode == Mode::Command {
			self.sync_bar();
			self.bar.handle_event(&ev.in_one_line(), &mut copied);
			let asked = self.bar.comp_request.take() == Some(true);        // Ctrl+Space
			self.bar_typed();
			if asked {
				self.complete(true);
			}
		} else if let Some(t) = self.jot.term() {
			match ev {
				Event::Text(text) => t.input(&text),
				Event::Paste(text) => t.paste(&text),
				_ => {}                         // terminal_key has seen the keys
			}
		} else if let Event::Text(key) = &ev && self.jot.in_folder() {
			self.jot.folder_key(key);
		} else {
			self.jot.ed.handle_event(&ev, &mut copied);
		}
		if let Some(text) = copied {
			cx.write_to_clipboard(ClipboardItem::new_string(text));
		}
	}

	// the command is what the bar has now
	fn bar_typed(&mut self) {
		if std::mem::take(&mut self.bar.changed) {
			self.jot.cmd = self.bar.buf.slice_string(0, self.bar.buf.len_chars());
			self.jot.hist_pos = None;        // typing makes the text the user's own again
			self.jot.cmd_edited();
		}
	}

	// Tab in the command bar: the next one of the status bar, or the list of the text when a plugin wants that
	fn complete(&mut self, forward: bool) {
		self.jot.complete(forward);
		let Some((head, texts)) = self.jot.plugins.popup.take() else { return };
		self.sync_bar();
		self.bar.popup_colors = self.jot.theme.popup;
		self.bar.jump_to(self.bar.buf.len_chars());
		self.bar.open_texts(texts, head.chars().count());
		self.bar_typed();
	}

	fn after_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		self.jot.take_requests();
		self.close_if_asked(window, cx);
		cx.notify();
	}

	// `window` can be one of a plugin, outside of Jot
	fn close_if_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
		if !self.jot.close || !self.jot.may_close() {
			return;
		}
		if window.window_handle() == self.main {
			return window.remove_window();
		}
		let main = self.main;
		cx.defer(move |cx| {
			let _ = main.update(cx, |_, window, _| window.remove_window());     // an error: it is closed already
		});
	}

	fn active(&mut self) -> &mut Editor {
		if self.jot.mode == Mode::Command {
			return &mut self.bar;
		}
		if let Some(i) = self.jot.window_keyboard().and_then(|id| self.jot.plugins.windows.list.iter().position(|w| w.id == id)) {
			return &mut self.jot.plugins.windows.list[i].ed;
		}
		&mut self.jot.ed
	}

	// the keyboard is for the text: not for the command bar, a terminal or a window of a plugin
	fn typing_in_text(&self) -> bool {
		self.jot.mode == Mode::Edit && self.jot.term().is_none() && self.jot.window_keyboard().is_none()
	}

	fn bar_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window) {
		if self.jot.mode == Mode::Command {
			self.bar.mouse_down(ev.position, ev.click_count, ev.modifiers, window);
		}
	}

	fn text_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window) {
		let j = &mut self.jot;
		j.focus_text();
		if j.mode == Mode::Command {
			j.inc_stay();                  // the click is on what the window shows now
			j.set_mode(Mode::Edit);        // the keyboard goes where the click went
		}
		let caret = (j.ed.caret, j.ed.anchor);
		j.ed.mouse_down(ev.position, ev.click_count, ev.modifiers, window);
		// it selected a word, so the click was on a name and not on a scroll bar
		if ev.click_count == 2 && j.in_folder() && j.ed.caret != j.ed.anchor {
			j.open_entry();
		}
		self.moved(caret);
	}
}

// Does this shortcut change the lines of the text at its caret? Not from a window beside it.
fn changes_lines(text: &str) -> bool {
	matches!(text.trim_end_matches("<CR>").trim(), ":comment" | ":gc" | ":mu" | ":moveup" | ":md" | ":movedown")
}

impl Render for JotView {
	fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
		self.begin_frame(window, cx);
		let font = editor::font_of(&self.jot.font_family, self.jot.ligatures);
		let (char_w, status_h) = editor::cell_size(&font, self.jot.status_font_px, window);
		let (_, cmd_h) = editor::cell_size(&font, self.jot.cmd_font_px, window);
		let (text_w, text_h) = editor::cell_size(&font, self.jot.font_px, window);
		let width = f32::from(window.viewport_size().width);
		let status = self.render_status(char_w, width - 14.0);
		let tabs = self.jot.showtabs.then(|| self.render_tabs(status_h, cx));
		let splash = self.jot.splash.then(|| self.render_splash(text_h));
		let below = status_h + 4.0 + cmd_h + 11.0;        // the status bar and the command bar
		let bottom = f32::from(window.viewport_size().height) - below;
		self.measure_panel(width, bottom, status_h, (text_w, text_h));
		let panel = self.jot.panel.is_visible().then(|| self.render_panel(bottom, status_h, text_h, cx));
		let top = if self.jot.showtabs { status_h + 12.0 } else { 2.0 };
		let beside = (top, bottom - self.panel_height(status_h, text_h) - 2.0);
		let (windows, (left, right)) = self.render_windows(width, bottom, beside, (text_w, text_h), window, cx);
		cx.emit(external::Drawn);
		let (j, view) = (&self.jot, cx.entity());
		let t = &j.theme;
		div().relative().size_full().flex().flex_col().bg(t.border).font(font).text_color(t.font).whitespace_nowrap()
			.track_focus(&self.focus).on_key_down(cx.listener(Self::on_key))
			.capture_any_mouse_down(cx.listener(|this, _, _, cx| if !this.jot.pending.is_empty() {
				this.jot.pending.clear();            // a click gives up the chord
				cx.notify();
			}))
			.when(self.resizing.is_some(), |d| d
				.on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
					this.drag_edge(ev.position.y.into(), ev.pressed_button == Some(MouseButton::Left), text_h);
					cx.notify();
				}))
				.on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.resizing = None)))
			.children(tabs)
			.child(div().relative().flex_1().min_h_0().ml(px(left)).mr(px(right)).px(px(2.0)).pt(px(if j.showtabs { 0.0 } else { 2.0 })).pb(px(2.0))
				.map(|d| match j.full {
					Some(n) => d.child(TerminalArea { view: view.clone(), n }),
					None => d.child(TextArea { view: view.clone(), bar: false }),
				})
				.children(splash))
			.children(panel)
			.child(status.flex_none().bg(t.sbackground).border_y_2().border_color(t.sborder).text_size(px(j.status_font_px)).line_height(px(status_h)))
			.child(div().flex_none().bg(t.cborder).px(px(2.0)).pt(px(2.0)).pb(px(5.0))
				.child(div().h(px(cmd_h + 4.0)).flex().flex_row()
					.children(j.question().map(|q| div().flex_none().max_w(relative(0.6)).overflow_hidden().h_full().px(px(4.0)).bg(t.cbackground)
						.text_size(px(j.cmd_font_px)).line_height(px(cmd_h + 4.0)).child(q.to_owned())))
					.child(div().flex_1().min_w_0().h_full().child(TextArea { view: view.clone(), bar: true }))))
			.children(windows)
			.child(gpui::canvas(|_, _, _| (), move |_, _, window, cx| view.update(cx, |this, cx| if this.keys_outside().is_none() { paint_all(&mut this.active().popup, window, cx) })).absolute().size_full())
			.children(self.render_drag((text_w, text_h), cx))
			.children(j.frozen().then(|| div().absolute().inset_0().occlude()))      // no mouse either
	}
}

// Typed text, and the input methods of the system. What is being composed is only shown (Editor::composing); the text
// gets it when it is done. The system does not see the text of the document.
impl EntityInputHandler for JotView {
	fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
		None
	}

	fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
		Some(UTF16Selection { range: 0..0, reversed: false })
	}

	fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
		let window = self.jot.window_keyboard().and_then(|id| self.jot.plugins.windows.list.iter().find(|w| w.id == id));
		let ed = if self.jot.mode == Mode::Command { &self.bar } else { window.map_or(&self.jot.ed, |w| &w.ed) };
		(!ed.composing.is_empty()).then(|| 0..ed.composing.encode_utf16().count())
	}

	fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
		self.active().composing.clear();
		cx.notify();
	}

	fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
		self.active().composing.clear();
		if self.jot.frozen() {
			return self.typed.push_back(Typed::Text(text.to_owned()));
		}
		self.jot.pending.clear();           // text without a key press (an input method, the emoji panel) gives up a chord
		let caret = (self.jot.ed.caret, self.jot.ed.anchor);
		self.send(Event::Text(text.to_owned()), cx);
		self.moved(caret);
		self.after_input(window, cx);
	}

	fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
		self.active().composing = text.replace(['\n', '\r'], " ");
		cx.notify();
	}

	fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
		Some(self.active().caret_bounds)
	}

	fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
		None
	}
}

// ---------------------------------------------------------------- the element that draws an Editor

fn paint_all(list: &mut Vec<Paint>, window: &mut Window, cx: &mut App) {
	for p in list.drain(..) {
		match p {
			Paint::Quad(q) => window.paint_quad(q),
			Paint::Text(at, line, row_h) => {
				let _ = line.paint(at, row_h, gpui::TextAlign::Left, None, window, cx);     // a glyph that cannot be drawn is left out
			}
		}
	}
}

// a layout that is as large as what the element is in
fn fill_parent(window: &mut Window, cx: &mut App) -> LayoutId {
	let mut style = Style::default();
	style.size = size(relative(1.0).into(), relative(1.0).into());
	window.request_layout(style, [], cx)
}

// `f` gets what the mouse does, wherever it is
fn on_mouse<E: gpui::MouseEvent>(view: &Entity<JotView>, window: &mut Window, f: impl Fn(&mut JotView, &E, &mut Window, &mut Context<JotView>) + 'static) {
	let view = view.clone();
	window.on_mouse_event(move |ev: &E, phase, window, cx| {
		if phase == DispatchPhase::Bubble {
			view.update(cx, |this, cx| f(this, ev, window, cx));
		}
	});
}

// how far the wheel goes, in pixels: right and down. Shift + wheel scrolls sideways
fn wheel_delta(ev: &ScrollEvent, row_h: f32) -> (f32, f32) {
	let d = ev.delta.pixel_delta(px(row_h));
	let (dx, dy) = (f32::from(d.x), f32::from(d.y));
	if ev.modifiers.shift && dx == 0.0 { (dy, 0.0) } else { (dx, dy) }
}

struct TextArea {
	view: Entity<JotView>,
	bar: bool,
}

impl Element for TextArea {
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
			let style = this.jot.style(self.bar);
			if self.bar {
				return this.bar.show(bounds, &style, None, this.jot.mode == Mode::Command, now, &this.wake, window);
			}
			let cell = editor::cell_size(&editor::font_of(&this.jot.font_family, false), this.jot.font_px, window);
			this.jot.panel.full_size = terminal::cells(bounds, cell);       // for one that is going to be opened here
			let focused = this.typing_in_text();
			let re = this.jot.highlight_regex().cloned();   // cloning a Regex is cheap
			this.jot.ed.show(bounds, &style, re.as_ref(), focused, now, &this.wake, window)
		});
		(window.insert_hitbox(bounds, HitboxBehavior::Normal), paint)
	}

	fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), (hitbox, list): &mut Self::PrepaintState, window: &mut Window, cx: &mut App) {
		let this = self.view.read(cx);
		let (bar, focus, active) = (self.bar, this.focus.clone(), if self.bar { this.jot.mode == Mode::Command } else { this.typing_in_text() });
		if active {
			window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);
		}
		if active || !bar {
			window.set_cursor_style(CursorStyle::IBeam, hitbox);
		}
		window.with_content_mask(Some(ContentMask { bounds }), |window| paint_all(list, window, cx));

		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &MouseDownEvent, window, cx| {
			if ev.button == MouseButton::Left && hit.is_hovered(window) {
				focus.focus(window, cx);
				if bar { this.bar_mouse_down(ev, window) } else { this.text_mouse_down(ev, window) }
				this.after_input(window, cx);
			}
		});
		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &MouseMoveEvent, window, cx| {
			let ed = if bar { &mut this.bar } else { &mut this.jot.ed };
			let moved = ed.mouse_move(ev.position, ev.pressed_button == Some(MouseButton::Left), window);
			let left = !hit.is_hovered(window) && ed.hover_pos.take().is_some();
			if moved || left {
				cx.notify();
			}
		});
		on_mouse(&self.view, window, move |this, ev: &MouseUpEvent, _, cx| {
			if ev.button == MouseButton::Left {
				if bar { this.bar.mouse_up() } else { this.jot.ed.mouse_up() }
				cx.notify();
			}
		});
		let hit = hitbox.clone();
		on_mouse(&self.view, window, move |this, ev: &ScrollEvent, window, cx| {
			if !bar && hit.should_handle_scroll(window) {
				this.jot.text_wheel(ev);
				cx.notify();
			}
		});
	}
}

#[cfg(test)]
mod tests;
