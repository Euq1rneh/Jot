// The user moves or resizes a window of a plugin with the mouse: jot.window({ movable = true, resizable = true }).
// The upper line of its frame moves it, the other three and the lower corners resize it. Everything goes in whole cells.

use super::*;
use super::window::PAD;
use crate::plugins::windows::{Border, Grab, Place, Side, Win};

pub struct Drag {
	id: u64,
	grab: Grab,
	from: Point<Pixels>,
	start: Place,
}

// left, top, width, height
type Area = (f32, f32, f32, f32);

fn cursor(grab: Grab) -> CursorStyle {
	match grab {
		Grab::Move => CursorStyle::OpenHand,
		Grab::Resize(0, _) => CursorStyle::ResizeUpDown,
		Grab::Resize(_, false) => CursorStyle::ResizeLeftRight,
		Grab::Resize(-1, true) => CursorStyle::ResizeUpRightDownLeft,
		Grab::Resize(_, true) => CursorStyle::ResizeUpLeftDownRight,
	}
}

// Where a window can be taken hold of. `text` is where its text is, with the padding. Without a border the few pixels at
// the edge do. A later one is over the ones before it.
pub fn handles(w: &Win, border: Border, (x, y, width, height): Area, cell: (f32, f32)) -> Vec<(Grab, Area)> {
	let (thick, high, out) = if border == Border::None { (PAD, PAD, 0.0) } else { (cell.0, cell.1, cell.1) };
	let (left, top, right, bottom) = (x - thick, y - out, x + width, y + height + out - high);
	let mut all = Vec::new();
	if w.resizable {
		let edge = |x: f32| (x, top, thick, bottom + high - top);
		if w.side != Some(Side::Left) {
			all.push((Grab::Resize(-1, false), edge(left)));
		}
		if w.side != Some(Side::Right) {
			all.push((Grab::Resize(1, false), edge(right)));
		}
		// a line to type in has one row
		if w.side.is_none() && (!w.input || w.multiline) {
			let corner = 2.0 * thick;
			all.push((Grab::Resize(0, true), (left, bottom, right + thick - left, high)));
			all.push((Grab::Resize(-1, true), (left, bottom, corner, high)));
			all.push((Grab::Resize(1, true), (right + thick - corner, bottom, corner, high)));
		}
	}
	if w.movable && w.side.is_none() {
		all.push((Grab::Move, (left, top, right + thick - left, high)));
	}
	all
}

impl JotView {
	pub fn render_handle(&self, w: &Win, (grab, (x, y, width, height)): (Grab, Area), cx: &mut Context<Self>) -> gpui::AnyElement {
		let (id, start) = (w.id, self.jot.plugins.place(w));
		div().debug_selector(move || format!("{grab:?} {id}")).absolute().left(px(x)).top(px(y)).w(px(width)).h(px(height)).occlude().cursor(cursor(grab))
			.on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
				this.drag = Some(Drag { id, grab, from: ev.position, start });
				cx.notify();
			}))
			.into_any_element()
	}

	// Over everything while something is dragged. The pointer can go anywhere then, also out of Jot.
	pub fn render_drag(&self, cell: (f32, f32), cx: &mut Context<Self>) -> Option<Div> {
		let drag = self.drag.as_ref()?;
		let view = cx.entity();
		let watch = gpui::canvas(|_, _, _| (), move |_, _, window, _| {
			on_mouse(&view, window, move |this, ev: &MouseMoveEvent, _, cx| this.drag_to(ev, cell, cx));
			on_mouse(&view, window, |this, _: &MouseUpEvent, _, cx| {
				this.drag = None;
				cx.notify();
			});
		});
		Some(div().absolute().inset_0().occlude().cursor(cursor(drag.grab)).child(watch))
	}

	fn drag_to(&mut self, ev: &MouseMoveEvent, cell: (f32, f32), cx: &mut Context<Self>) {
		let Some(Drag { id, grab, from, start }) = self.drag else { return };
		if ev.pressed_button == Some(MouseButton::Left) {
			let by = ev.position - from;
			let cells = |d: Pixels, cell: f32| (f32::from(d) / cell).round() as i64;
			self.jot.plugins.drag(id, grab, start, (cells(by.x, cell.0), cells(by.y, cell.1)));
		} else {
			self.drag = None;               // it was released where Jot could not see it
		}
		cx.notify();
	}
}
