//! Right-click Cut / Copy / Paste menu for text fields.
//!
//! egui's `TextEdit` has no context menu, and it moves the cursor on *any* mouse press,
//! so a right-click used to throw the selection away before anything could act on it.
//! [`EditMenu::edit_menu`] remembers each field's selection, puts it back after a
//! right-click, and shows the menu. The menu items don't edit the string themselves: they
//! queue the same events Ctrl+X / Ctrl+C / Ctrl+V / Ctrl+A produce, which the field handles
//! on the next frame (see [`inject_pending`]), so undo, password fields and single-line
//! newline handling behave exactly as they do from the keyboard.

use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use egui::{Event, Id, Key, Modifiers, PointerButton, Response};
use egui_phosphor::regular as ic;

/// Where the events queued by the menu wait for the next frame.
fn pending_id() -> Id {
    Id::unique("swftp_edit_menu_pending")
}

pub trait EditMenu: Sized {
    /// Adds the right-click edit menu to a text field.
    fn edit_menu(self) -> Self;
    /// Like [`EditMenu::edit_menu`] for a password field: no Cut or Copy.
    fn password_menu(self) -> Self;
}

impl EditMenu for Response {
    fn edit_menu(self) -> Self {
        attach(&self, false);
        self
    }
    fn password_menu(self) -> Self {
        attach(&self, true);
        self
    }
}

fn attach(response: &Response, password: bool) {
    if !response.enabled() {
        return;
    }
    let ctx = &response.ctx;
    let id = response.id;
    let saved_id = id.with("swftp_edit_menu_sel");
    let right_pressed = response.hovered() && ctx.input(|i| i.pointer.button_pressed(PointerButton::Secondary));
    let menu_open = response.context_menu_opened();
    let saved: Option<(usize, usize)> = ctx.data(|d| d.get_temp(saved_id));

    if right_pressed {
        // The field has just collapsed its selection to the pointer; put back what it had
        // when it was focused last frame (if it wasn't focused, keep the new caret).
        if let (Some((a, b)), Some(mut state)) = (saved, TextEditState::load(ctx, id)) {
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
            state.store(ctx, id);
        }
    } else if !menu_open {
        let sel = if response.has_focus() {
            TextEditState::load(ctx, id).and_then(|s| s.cursor.char_range()).map(|r| {
                let r = r.as_sorted_char_range();
                (r.start.0, r.end.0)
            })
        } else {
            None
        };
        ctx.data_mut(|d| match sel {
            Some(sel) => {
                d.insert_temp(saved_id, sel);
            }
            None => {
                d.remove::<(usize, usize)>(saved_id);
            }
        });
    }

    response.context_menu(|ui| {
        let has_sel = saved.is_some_and(|(a, b)| a != b);
        let mut queued: Option<Vec<Event>> = None;
        if ui.add_enabled(has_sel && !password, egui::Button::new(format!("{}  Cut", ic::SCISSORS)).shortcut_text("Ctrl+X")).clicked() {
            queued = Some(vec![Event::Cut]);
        }
        if ui.add_enabled(has_sel && !password, egui::Button::new(format!("{}  Copy", ic::COPY)).shortcut_text("Ctrl+C")).clicked() {
            queued = Some(vec![Event::Copy]);
        }
        if ui.add(egui::Button::new(format!("{}  Paste", ic::CLIPBOARD_TEXT)).shortcut_text("Ctrl+V")).clicked() {
            queued = Some(clipboard_text().map(Event::Paste).into_iter().collect());
        }
        if ui.add_enabled(has_sel, egui::Button::new(format!("{}  Delete", ic::BACKSPACE)).shortcut_text("Del")).clicked() {
            queued = Some(vec![key(Key::Delete, Modifiers::NONE)]);
        }
        ui.separator();
        if ui.add(egui::Button::new(format!("{}  Select all", ic::SELECTION_ALL)).shortcut_text("Ctrl+A")).clicked() {
            queued = Some(vec![key(Key::A, Modifiers::COMMAND)]);
        }
        if let Some(events) = queued {
            // Clicking the menu takes focus from the field, and the field drops its selection
            // when it loses focus. Give both back so the field acts on what was selected.
            if let (Some((a, b)), Some(mut state)) = (saved, TextEditState::load(ui.ctx(), id)) {
                state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
                state.store(ui.ctx(), id);
            }
            ui.memory_mut(|m| m.request_focus(id));
            ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<Vec<Event>>(pending_id()).extend(events));
            ui.ctx().request_repaint();
            ui.close();
        }
    });
}

fn key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }
}

fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok().filter(|t| !t.is_empty())
}

/// Hands the events queued by an edit menu to the frame about to run. Call from
/// `eframe::App::raw_input_hook`.
pub fn inject_pending(ctx: &egui::Context, raw_input: &mut egui::RawInput) {
    let events = ctx.data_mut(|d| d.remove_temp::<Vec<Event>>(pending_id()));
    if let Some(events) = events {
        raw_input.events.extend(events);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Pos2, RawInput, Rect, vec2};

    /// Drives a single text field through real pointer input, one frame per call.
    struct Harness {
        ctx: Context,
        text: String,
        field: Rect,
        field_id: Id,
        password: bool,
        copied: String,
        time: f64,
    }

    impl Harness {
        fn new(text: &str, password: bool) -> Self {
            let mut h =
                Harness { ctx: Context::default(), text: text.into(), field: Rect::NOTHING, field_id: Id::NULL, password, copied: String::new(), time: 0.0 };
            h.frame(vec![]);
            h.frame(vec![]);
            h
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let mut input =
                RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))), time: Some(self.time), events, ..Default::default() };
            inject_pending(&self.ctx, &mut input);
            let (text, password) = (&mut self.text, self.password);
            let mut field = (Rect::NOTHING, Id::NULL);
            let mut out = self.ctx.run_ui(input, |ui| {
                let r = ui.add(egui::TextEdit::singleline(text).password(password).desired_width(300.0));
                field = (r.rect, r.id);
                if password {
                    r.password_menu()
                } else {
                    r.edit_menu()
                };
            });
            // No renderer here: discard the font-atlas updates, or epaint panics on drop in debug builds.
            out.textures_delta.clear();
            (self.field, self.field_id) = field;
            for cmd in out.platform_output.commands {
                if let egui::OutputCommand::CopyText(t) = cmd {
                    self.copied = t;
                }
            }
        }

        fn click(&mut self, at: Pos2, button: PointerButton) {
            let ev = |pressed| Event::PointerButton { pos: at, button, pressed, modifiers: Modifiers::NONE };
            self.time += 1.0; // never a double-click
            self.frame(vec![Event::PointerMoved(at)]);
            self.frame(vec![ev(true)]);
            self.frame(vec![ev(false)]);
            self.frame(vec![]);
        }

        fn select(&mut self, a: usize, b: usize) {
            let p = self.field.center();
            self.click(p, PointerButton::Primary);
            let mut st = TextEditState::load(&self.ctx, self.field_id).unwrap();
            st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
            st.store(&self.ctx, self.field_id);
            self.frame(vec![]);
        }

        fn selection(&self) -> Option<(usize, usize)> {
            let r = TextEditState::load(&self.ctx, self.field_id)?.cursor.char_range()?.as_sorted_char_range();
            Some((r.start.0, r.end.0))
        }

        fn menu_open(&self) -> bool {
            egui::Popup::is_id_open(&self.ctx, egui::Popup::default_response_id(&self.response()))
        }

        fn response(&self) -> Response {
            self.ctx.read_response(self.field_id).unwrap()
        }

        /// The menu's buttons, top to bottom: Cut, Copy, Paste, Delete, Select all.
        fn menu_items(&self) -> Vec<Rect> {
            let mut items: Vec<Rect> = self.ctx.viewport(|vp| {
                vp.prev_pass
                    .widgets
                    .layers()
                    .filter(|(l, _)| l.order == egui::Order::Foreground)
                    .flat_map(|(_, w)| w.iter().filter(|w| w.sense.senses_click() && w.rect.height() < 40.0).map(|w| w.rect).collect::<Vec<_>>())
                    .collect()
            });
            items.sort_by(|a, b| a.top().total_cmp(&b.top()));
            items
        }

        fn right_click_menu(&mut self) {
            let p = self.field.center() + vec2(40.0, 0.0);
            self.click(p, PointerButton::Secondary);
            assert!(self.menu_open(), "right-click should open the menu");
        }

        fn choose(&mut self, index: usize) {
            let items = self.menu_items();
            assert_eq!(items.len(), 5, "menu items: {items:?}");
            self.click(items[index].center(), PointerButton::Primary);
            self.frame(vec![]);
        }
    }

    #[test]
    fn right_click_keeps_the_selection() {
        let mut h = Harness::new("hello world", false);
        h.select(0, 5);
        assert_eq!(h.selection(), Some((0, 5)));
        h.right_click_menu();
        assert_eq!(h.selection(), Some((0, 5)));
    }

    #[test]
    fn copy_and_cut_from_the_menu() {
        let mut h = Harness::new("hello world", false);
        h.select(6, 11);
        h.right_click_menu();
        h.choose(1); // Copy
        assert_eq!(h.copied, "world");
        assert_eq!(h.text, "hello world");
        assert!(!h.menu_open());

        h.select(0, 6);
        h.right_click_menu();
        h.choose(0); // Cut
        assert_eq!(h.copied, "hello ");
        assert_eq!(h.text, "world");
    }

    #[test]
    fn delete_and_select_all_from_the_menu() {
        let mut h = Harness::new("hello world", false);
        h.select(5, 11);
        h.right_click_menu();
        h.choose(3); // Delete
        assert_eq!(h.text, "hello");

        h.select(1, 1);
        h.right_click_menu();
        h.choose(4); // Select all
        assert_eq!(h.selection(), Some((0, 5)));
    }

    #[test]
    fn paste_event_replaces_the_selection() {
        // The clipboard itself is the OS's; check the queued Paste lands like Ctrl+V.
        let mut h = Harness::new("hello world", false);
        h.select(6, 11);
        h.ctx.memory_mut(|m| m.request_focus(h.field_id));
        h.ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<Event>>(pending_id()).push(Event::Paste("there".into())));
        h.frame(vec![]);
        assert_eq!(h.text, "hello there");
    }

    #[test]
    fn password_fields_do_not_copy() {
        let mut h = Harness::new("secret", true);
        h.select(0, 6);
        h.right_click_menu();
        h.choose(1); // Copy (disabled)
        assert_eq!(h.copied, "");
        assert_eq!(h.text, "secret");
    }
}
