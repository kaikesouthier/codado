//! Terminal input: keys, mouse, paste, completion popups and the composer.

use super::*;
use crate::commands::{self, Parsed};
use crate::mentions;
use crate::paste::{CharAction, EnterAction, PasteKind, classify_paste};
use crossterm::event::{Event as CEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Position;

#[derive(Clone, Copy)]
struct Mods {
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl Mods {
    fn of(k: &KeyEvent) -> Self {
        Self {
            ctrl: k.modifiers.contains(KeyModifiers::CONTROL),
            alt: k.modifiers.contains(KeyModifiers::ALT),
            shift: k.modifiers.contains(KeyModifiers::SHIFT),
        }
    }

    fn none(&self) -> bool {
        !self.ctrl && !self.alt && !self.shift
    }

    fn ctrl_only(&self) -> bool {
        self.ctrl && !self.alt
    }

    fn alt_only(&self) -> bool {
        self.alt && !self.ctrl
    }
}

/// A printable char typed into a text field. AltGr arrives as Ctrl+Alt on Windows.
fn text_char(k: &KeyEvent) -> Option<char> {
    let m = Mods::of(k);
    match k.code {
        KeyCode::Char(c) if (!m.ctrl && !m.alt) || (m.ctrl && m.alt) => Some(c),
        _ => None,
    }
}

fn is_ctrl(k: &KeyEvent, c: char) -> bool {
    Mods::of(k).ctrl_only() && matches!(k.code, KeyCode::Char(x) if x.eq_ignore_ascii_case(&c))
}

fn is_alt(k: &KeyEvent, c: char) -> bool {
    Mods::of(k).alt_only() && matches!(k.code, KeyCode::Char(x) if x.eq_ignore_ascii_case(&c))
}

/// Single-line editing shared by the overlay search boxes and the deny-note input.
/// Returns true when the text changed.
fn line_edit(ed: &mut Editor, k: &KeyEvent) -> bool {
    let m = Mods::of(k);
    match k.code {
        KeyCode::Backspace if m.ctrl || m.alt => ed.delete_word_back(),
        KeyCode::Backspace => ed.backspace(),
        KeyCode::Delete => ed.delete(),
        KeyCode::Left if m.ctrl || m.alt => {
            ed.word_left();
            return false;
        }
        KeyCode::Right if m.ctrl || m.alt => {
            ed.word_right();
            return false;
        }
        KeyCode::Left => {
            ed.left();
            return false;
        }
        KeyCode::Right => {
            ed.right();
            return false;
        }
        KeyCode::Home => {
            ed.move_to_start();
            return false;
        }
        KeyCode::End => {
            ed.move_to_end();
            return false;
        }
        KeyCode::Char('u') if m.ctrl_only() => ed.clear(),
        KeyCode::Char('w') | KeyCode::Char('h') if m.ctrl_only() => ed.delete_word_back(),
        _ => match text_char(k) {
            Some(c) => ed.insert_char(c),
            None => return false,
        },
    }
    true
}

impl App {
    pub fn on_terminal_event(&mut self, ev: CEvent) -> Vec<Action> {
        self.on_terminal_event_at(ev, Instant::now())
    }

    /// Like [`App::on_terminal_event`] with an explicit clock (tests, paste-burst timing).
    pub fn on_terminal_event_at(&mut self, ev: CEvent, now: Instant) -> Vec<Action> {
        self.now = now;
        let mut out = Vec::new();
        match ev {
            CEvent::Key(k) if k.kind == KeyEventKind::Press => self.on_key(k, &mut out),
            CEvent::Key(_) => {}
            CEvent::Paste(text) => self.on_paste(text, &mut out),
            CEvent::Mouse(m) => self.on_mouse(m, &mut out),
            CEvent::Resize(..) => self.dirty = true,
            CEvent::FocusGained | CEvent::FocusLost => {}
        }
        out
    }

    fn composer_has_focus(&self) -> bool {
        self.overlay.is_none() && self.perm_note.is_none() && self.pending_for_current().is_none()
    }

    fn on_key(&mut self, k: KeyEvent, out: &mut Vec<Action>) {
        self.dirty = true;
        let m = Mods::of(&k);
        // Before the burst detector, so Ctrl+C during a paste discards it instead of flushing.
        if is_ctrl(&k, 'c') {
            self.on_ctrl_c(out);
            return;
        }
        if self.composer_has_focus() && self.handle_burst(&k, out) {
            return;
        }
        self.ctrl_c_at = None;
        if is_ctrl(&k, 'l') {
            self.full_redraw = true;
            return;
        }
        if self.overlay.is_some() {
            self.overlay_key(&k, out);
            return;
        }
        if self.perm_note.is_some() {
            self.note_key(&k, out);
            return;
        }
        let prompt_up = self.pending_for_current().is_some();
        if prompt_up && self.permission_key(&k, m, out) {
            return;
        }
        if self.completion_visible() && self.completion_key(&k, m, out) {
            return;
        }
        if self.app_key(&k, m, out) {
            return;
        }
        if prompt_up {
            return;
        }
        self.editor_key(&k, m, out);
    }

    /// Paste-burst detection for consoles without bracketed paste. Returns true if consumed.
    fn handle_burst(&mut self, k: &KeyEvent, out: &mut Vec<Action>) -> bool {
        let now = self.now;
        if let Some(c) = text_char(k) {
            return match self.burst.on_char(c, now) {
                CharAction::Insert => false,
                CharAction::Buffered => true,
                CharAction::Begin { retract } => {
                    let mut prefix = self.composer.editor.retract_chars(retract);
                    prefix.push(c);
                    self.burst.start(prefix);
                    self.completion = None;
                    true
                }
            };
        }
        if k.code == KeyCode::Enter && k.modifiers.is_empty() {
            return match self.burst.on_enter(now) {
                EnterAction::Submit => false,
                EnterAction::Newline => {
                    self.composer.editor.newline();
                    self.after_edit(out);
                    true
                }
                EnterAction::Buffered => true,
                EnterAction::Begin { retract } => {
                    let mut prefix = self.composer.editor.retract_chars(retract);
                    prefix.push('\n');
                    self.burst.start(prefix);
                    self.completion = None;
                    true
                }
            };
        }
        if k.code == KeyCode::Tab && k.modifiers.is_empty() && self.burst.on_tab(now) {
            return true;
        }
        if let Some(text) = self.burst.on_other_key(now) {
            self.insert_paste(text, out);
        }
        false
    }

    fn on_ctrl_c(&mut self, out: &mut Vec<Action>) {
        if self.overlay.take().is_some() || self.perm_note.take().is_some() {
            return;
        }
        if self.burst.is_active() {
            let _ = self.burst.on_other_key(self.now);
            return;
        }
        if !self.composer.is_empty() {
            self.composer = Composer::default();
            self.completion = None;
            return;
        }
        if let Some(id) = self.current.clone()
            && self.is_busy(&id)
        {
            out.push(Action::Abort(id));
            self.notice(NoticeLevel::Info, "stopping…".into());
            return;
        }
        if self.ctrl_c_at.is_some_and(|t| self.now.saturating_duration_since(t) <= CTRL_C_WINDOW) {
            self.quit = true;
            out.push(Action::Quit);
        } else {
            self.ctrl_c_at = Some(self.now);
        }
    }

    fn overlay_key(&mut self, k: &KeyEvent, out: &mut Vec<Action>) {
        let Some(mut ov) = self.overlay.take() else { return };
        let m = Mods::of(k);
        let keep = match &mut ov {
            Overlay::Help { scroll } | Overlay::Text { scroll, .. } => match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => false,
                KeyCode::Up => {
                    *scroll = scroll.saturating_sub(1);
                    true
                }
                KeyCode::Down => {
                    *scroll = scroll.saturating_add(1);
                    true
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(10);
                    true
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(10);
                    true
                }
                _ => true,
            },
            Overlay::Confirm { action, scroll, .. } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    out.push((**action).clone());
                    false
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => false,
                KeyCode::Up => {
                    *scroll = scroll.saturating_sub(1);
                    true
                }
                KeyCode::Down => {
                    *scroll = scroll.saturating_add(1);
                    true
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(10);
                    true
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(10);
                    true
                }
                _ => true,
            },
            Overlay::ConfirmDelete { id, .. } => match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    out.push(Action::DeleteSession(id.clone()));
                    false
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => false,
                _ => true,
            },
            Overlay::Models(p) => match k.code {
                KeyCode::Esc => false,
                KeyCode::Up => {
                    p.move_by(-1);
                    true
                }
                KeyCode::Down => {
                    p.move_by(1);
                    true
                }
                KeyCode::PageUp => {
                    p.move_by(-8);
                    true
                }
                KeyCode::PageDown => {
                    p.move_by(8);
                    true
                }
                KeyCode::Enter => {
                    if let (Some(mi), Some(sid)) = (p.selected_model(&self.models).map(|m| m.model_ref()), self.current.clone()) {
                        self.set_model(sid, mi, None, out);
                    }
                    false
                }
                KeyCode::Char('r') if (m.ctrl_only()) || (m.none() && p.query.is_empty()) => {
                    p.loading = true;
                    out.push(Action::RefreshModels);
                    true
                }
                _ => {
                    if line_edit(&mut p.query, k) {
                        p.refilter(&self.models);
                    }
                    true
                }
            },
            Overlay::Sessions(sw) => match k.code {
                KeyCode::Esc => false,
                KeyCode::Up => {
                    sw.move_by(-1);
                    true
                }
                KeyCode::Down => {
                    sw.move_by(1);
                    true
                }
                KeyCode::PageUp => {
                    sw.move_by(-8);
                    true
                }
                KeyCode::PageDown => {
                    sw.move_by(8);
                    true
                }
                KeyCode::Enter => {
                    if let Some(id) = sw.selected_id(&self.sessions) {
                        self.focus_session(id, out);
                    }
                    false
                }
                _ if is_ctrl(k, 'n') => {
                    self.create_session(out);
                    false
                }
                _ if is_ctrl(k, 'x') => {
                    if let Some(id) = sw.selected_id(&self.sessions) {
                        let title = self.session(&id).map(sidebar::display_title).unwrap_or_default();
                        self.overlay = Some(Overlay::ConfirmDelete { id, title });
                    }
                    false
                }
                _ => {
                    if line_edit(&mut sw.query, k) {
                        sw.refilter(&self.sessions);
                    }
                    true
                }
            },
            Overlay::Image(v) => match k.code {
                KeyCode::Esc | KeyCode::Char('q') => false,
                _ if is_ctrl(k, 'i') => false,
                KeyCode::Left | KeyCode::Right if v.list.len() > 1 => {
                    let n = v.list.len();
                    v.index = if k.code == KeyCode::Left { (v.index + n - 1) % n } else { (v.index + 1) % n };
                    v.state = ImageState::Loading;
                    self.overlay = Some(ov);
                    self.load_viewer_image(out);
                    return;
                }
                _ => true,
            },
        };
        if keep && self.overlay.is_none() {
            self.overlay = Some(ov);
        }
        self.dirty = true;
    }

    fn note_key(&mut self, k: &KeyEvent, out: &mut Vec<Action>) {
        let Some((rid, ed)) = self.perm_note.as_mut() else { return };
        match k.code {
            KeyCode::Esc => self.perm_note = None,
            KeyCode::Enter => {
                let note = ed.text().trim().to_owned();
                let rid = rid.clone();
                out.push(Action::RespondPermission {
                    request_id: rid.clone(),
                    decision: PermissionDecision::Deny,
                    note: (!note.is_empty()).then_some(note),
                });
                for st in self.states.values_mut() {
                    st.pending.retain(|r| r.id != rid);
                }
                self.perm_note = None;
            }
            _ => {
                line_edit(ed, k);
            }
        }
    }

    fn permission_key(&mut self, k: &KeyEvent, m: Mods, out: &mut Vec<Action>) -> bool {
        if m.ctrl || m.alt {
            return false;
        }
        match k.code {
            KeyCode::Char('a') | KeyCode::Char('y') => self.respond_permission(PermissionDecision::AllowOnce, None, out),
            // Not offered (and so not accepted) when the request has no pattern to remember: the
            // daemon would treat it as "allow once" under a name that promises more.
            KeyCode::Char('A') => {
                if self.pending_for_current().is_some_and(|(req, _)| crate::overlays::offers_always(req)) {
                    self.respond_permission(PermissionDecision::AllowAlways, None, out);
                }
            }
            // The request's broader "always" (an MCP server's every tool), when it offers one.
            KeyCode::Char('S') => {
                if self.pending_for_current().is_some_and(|(req, _)| !req.always_options.is_empty()) {
                    self.allow_always_wide(out);
                } else {
                    return false;
                }
            }
            KeyCode::Char('d') | KeyCode::Char('D') => self.respond_permission(PermissionDecision::Deny, None, out),
            KeyCode::Char('n') | KeyCode::Char('N') => {
                if let Some((req, _)) = self.pending_for_current() {
                    self.perm_note = Some((req.id.clone(), Editor::new()));
                }
            }
            _ => return false,
        }
        true
    }

    pub(super) fn completion_visible(&self) -> bool {
        self.completion.as_ref().is_some_and(|c| !c.items.is_empty() || c.status.is_some())
    }

    fn completion_key(&mut self, k: &KeyEvent, m: Mods, out: &mut Vec<Action>) -> bool {
        let Some(c) = self.completion.as_mut() else { return false };
        let n = c.items.len();
        match k.code {
            KeyCode::Up if n > 0 => c.selected = (c.selected + n - 1) % n,
            KeyCode::Down if n > 0 => c.selected = (c.selected + 1) % n,
            KeyCode::Tab if n > 0 && m.none() => self.accept_completion(false, out),
            KeyCode::Enter if n > 0 && m.none() => self.accept_completion(true, out),
            KeyCode::Esc => {
                self.completion_dismissed = Some(self.composer.editor.token_before_cursor().0);
                self.completion = None;
            }
            _ => return false,
        }
        true
    }

    fn accept_completion(&mut self, run: bool, out: &mut Vec<Action>) {
        let Some(c) = self.completion.take() else { return };
        let Some(item) = c.items.get(c.selected).cloned() else { return };
        self.composer.editor.replace_range(c.start, c.end, &item.insert);
        match c.kind {
            CompKind::File => {
                let path = self.resolve_path(&item.label);
                self.attach_path(path, out);
            }
            CompKind::Command | CompKind::Arg => {
                if run && item.run {
                    self.submit(Delivery::Queue, out);
                    return;
                }
            }
        }
        self.after_edit(out);
    }

    fn attach_path(&mut self, path: String, out: &mut Vec<Action>) {
        if self.composer.attachments.iter().any(|a| a.source_path.as_deref() == Some(path.as_str())) {
            return;
        }
        out.push(Action::AttachPath { session_id: self.current.clone(), path });
    }

    fn page(&self) -> isize {
        (self.layout.transcript.height as isize - 2).max(1)
    }

    fn app_key(&mut self, k: &KeyEvent, m: Mods, out: &mut Vec<Action>) -> bool {
        match k.code {
            KeyCode::Esc => {
                if let Some(id) = self.current.clone()
                    && self.is_busy(&id)
                {
                    out.push(Action::Abort(id));
                    self.notice(NoticeLevel::Info, "stopping…".into());
                    return true;
                }
                if self.current_state().is_some_and(|s| s.scroll > 0) {
                    self.scroll_to_bottom();
                    return true;
                }
                false
            }
            _ if is_ctrl(k, 'b') => {
                self.sidebar_on = !self.sidebar_on;
                true
            }
            _ if is_ctrl(k, 'p') => {
                self.open_switcher();
                true
            }
            _ if is_ctrl(k, 'n') => {
                self.create_session(out);
                true
            }
            _ if is_ctrl(k, 'x') => {
                self.confirm_delete();
                true
            }
            _ if is_ctrl(k, 'o') => {
                self.toggle_tools();
                true
            }
            _ if is_ctrl(k, 't') => {
                self.toggle_reasoning();
                true
            }
            _ if is_ctrl(k, 'i') => {
                self.open_image_viewer(out);
                true
            }
            KeyCode::BackTab => {
                self.cycle_mode(out);
                true
            }
            _ if is_alt(k, 'm') => {
                self.cycle_mode(out);
                true
            }
            _ if is_ctrl(k, 'v') || is_alt(k, 'v') => {
                out.push(Action::PasteClipboard { session_id: self.current.clone() });
                true
            }
            _ if is_alt(k, 's') => {
                self.submit(Delivery::Steer, out);
                true
            }
            KeyCode::Enter if m.ctrl_only() => {
                self.submit(Delivery::Steer, out);
                true
            }
            KeyCode::PageUp => {
                let p = self.page();
                self.scroll_by(p);
                true
            }
            KeyCode::PageDown => {
                let p = self.page();
                self.scroll_by(-p);
                true
            }
            KeyCode::Home if m.ctrl || self.composer.editor.is_empty() => {
                self.scroll_to_top();
                true
            }
            KeyCode::End if m.ctrl || self.composer.editor.is_empty() => {
                self.scroll_to_bottom();
                true
            }
            KeyCode::F(1) => {
                self.overlay = Some(Overlay::Help { scroll: 0 });
                true
            }
            _ => false,
        }
    }

    fn editor_key(&mut self, k: &KeyEvent, m: Mods, out: &mut Vec<Action>) {
        let ed = &mut self.composer.editor;
        let edited = match k.code {
            KeyCode::Enter if m.shift || m.alt => {
                ed.newline();
                true
            }
            KeyCode::Enter if m.none() => {
                self.submit(Delivery::Queue, out);
                return;
            }
            KeyCode::Char('j') if m.ctrl_only() => {
                ed.newline();
                true
            }
            KeyCode::Char('u') if m.ctrl_only() => {
                ed.clear();
                self.composer.attachments.clear();
                true
            }
            KeyCode::Char('w') | KeyCode::Char('h') if m.ctrl_only() => {
                ed.delete_word_back();
                true
            }
            KeyCode::Char('a') if m.ctrl_only() => {
                ed.home();
                false
            }
            KeyCode::Char('e') if m.ctrl_only() => {
                ed.end();
                false
            }
            KeyCode::Char('d') if m.alt_only() => {
                ed.delete_word_forward();
                true
            }
            KeyCode::Backspace if m.ctrl || m.alt => {
                ed.delete_word_back();
                true
            }
            KeyCode::Backspace => {
                if ed.is_empty() {
                    self.composer.attachments.pop();
                } else {
                    ed.backspace();
                }
                true
            }
            KeyCode::Delete if m.ctrl => {
                ed.delete_word_forward();
                true
            }
            KeyCode::Delete => {
                ed.delete();
                true
            }
            KeyCode::Left if m.ctrl || m.alt => {
                ed.word_left();
                false
            }
            KeyCode::Right if m.ctrl || m.alt => {
                ed.word_right();
                false
            }
            KeyCode::Left => {
                ed.left();
                false
            }
            KeyCode::Right => {
                ed.right();
                false
            }
            KeyCode::Home => {
                ed.home();
                false
            }
            KeyCode::End => {
                ed.end();
                false
            }
            KeyCode::Up => {
                if !ed.up() {
                    self.history_prev();
                }
                false
            }
            KeyCode::Down => {
                if !ed.down() {
                    self.history_next();
                }
                false
            }
            KeyCode::Tab => {
                self.completion_dismissed = None;
                false
            }
            _ => match text_char(k) {
                Some(c) => {
                    ed.insert_char(c);
                    true
                }
                None => return,
            },
        };
        if edited {
            self.after_edit(out);
        } else {
            self.update_completion(out);
        }
    }

    pub(super) fn after_edit(&mut self, out: &mut Vec<Action>) {
        self.composer.history_pos = None;
        self.composer.history_draft = None;
        let start = self.composer.editor.token_before_cursor().0;
        if self.completion_dismissed.is_some_and(|d| d != start) {
            self.completion_dismissed = None;
        }
        self.update_completion(out);
        self.dirty = true;
    }

    fn load_history_entry(&mut self, text: &str, cursor_at_start: bool) {
        let ed = &mut self.composer.editor;
        ed.clear();
        if text.lines().count() > crate::editor::PASTE_COLLAPSE_LINES || text.chars().count() > crate::editor::PASTE_COLLAPSE_CHARS {
            ed.paste(text);
        } else {
            ed.set_text(text);
        }
        if cursor_at_start {
            ed.move_to_start();
        }
        self.completion = None;
    }

    fn history_prev(&mut self) {
        let Some(id) = self.current.clone() else { return };
        let Some(hist) = self.states.get(&id).map(|s| s.history.clone()) else { return };
        if hist.is_empty() {
            return;
        }
        let pos = match self.composer.history_pos {
            None => {
                let ed = &self.composer.editor;
                self.composer.history_draft = Some((ed.text().to_owned(), ed.pastes().to_vec()));
                hist.len() - 1
            }
            Some(0) => return,
            Some(p) => p - 1,
        };
        let entry = hist[pos].clone();
        self.load_history_entry(&entry, true);
        self.composer.history_pos = Some(pos);
    }

    fn history_next(&mut self) {
        let Some(pos) = self.composer.history_pos else { return };
        let Some(id) = self.current.clone() else { return };
        let hist = self.states.get(&id).map(|s| s.history.clone()).unwrap_or_default();
        if pos + 1 < hist.len() {
            let entry = hist[pos + 1].clone();
            self.load_history_entry(&entry, false);
            self.composer.history_pos = Some(pos + 1);
        } else {
            let (text, pastes) = self.composer.history_draft.take().unwrap_or_default();
            self.composer.editor.set_state(text, pastes);
            self.composer.history_pos = None;
        }
    }

    fn push_history(&mut self, text: &str) {
        let Some(id) = self.current.clone() else { return };
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let st = self.state_mut(&id);
        if st.history.last().map(String::as_str) != Some(text) {
            st.history.push(text.to_owned());
        }
        if st.history.len() > 500 {
            st.history.remove(0);
        }
    }

    pub(super) fn submit(&mut self, delivery: Delivery, out: &mut Vec<Action>) {
        if self.burst.is_active() {
            return;
        }
        let has_pastes = !self.composer.editor.pastes().is_empty();
        let mut text = self.composer.editor.expanded();
        if text.trim().is_empty() && self.composer.attachments.is_empty() {
            return;
        }
        if !has_pastes && let Some(parsed) = commands::parse(&text) {
            match parsed {
                Parsed::Command(cmd) => {
                    let typed = text.trim().to_owned();
                    self.push_history(&typed);
                    self.composer.editor.clear();
                    self.composer.history_pos = None;
                    self.composer.history_draft = None;
                    self.completion = None;
                    self.exec_command(cmd, out);
                    return;
                }
                Parsed::Error(e) => {
                    self.notice(NoticeLevel::Error, e);
                    return;
                }
                Parsed::Text(t) => text = t,
            }
        }
        let Some(sid) = self.current.clone() else {
            self.notice(NoticeLevel::Warn, "no session is open yet".into());
            return;
        };
        let busy = self.is_busy(&sid);
        let delivery = if busy { delivery } else { Delivery::Queue };
        let text = text.trim_end().trim_start_matches(['\n', '\r']).to_owned();
        let attachments: Vec<AttachmentId> = self.composer.attachments.iter().map(|a| a.id.clone()).collect();
        out.push(Action::SendMessage { session_id: sid.clone(), text: text.clone(), attachments, delivery });
        if busy {
            self.queued_local.push(QueuedLocal { session: sid, text: text.clone(), delivery });
        }
        self.push_history(&text);
        self.composer = Composer::default();
        self.completion = None;
        self.completion_dismissed = None;
        self.scroll_to_bottom();
    }

    pub(super) fn insert_paste(&mut self, text: String, out: &mut Vec<Action>) {
        match classify_paste(&text) {
            PasteKind::Paths(paths) => {
                if paths.len() == 1 {
                    self.paste_fallback.insert(paths[0].clone(), text);
                }
                for p in paths {
                    self.attach_path(p, out);
                }
            }
            PasteKind::Text => {
                self.composer.editor.paste(&text);
                self.after_edit(out);
            }
        }
        self.dirty = true;
    }

    fn on_paste(&mut self, text: String, out: &mut Vec<Action>) {
        self.dirty = true;
        let single_line = || crate::editor::sanitize(&text).replace('\n', " ");
        if let Some(ov) = self.overlay.as_mut() {
            match ov {
                Overlay::Models(p) => {
                    p.query.insert_str(&single_line());
                    p.refilter(&self.models);
                }
                Overlay::Sessions(sw) => {
                    sw.query.insert_str(&single_line());
                    sw.refilter(&self.sessions);
                }
                _ => {}
            }
            return;
        }
        if let Some((_, ed)) = self.perm_note.as_mut() {
            ed.insert_str(&single_line());
            return;
        }
        if self.pending_for_current().is_some() {
            return;
        }
        if text.is_empty() {
            out.push(Action::PasteClipboard { session_id: self.current.clone() });
            return;
        }
        if let Some(t) = self.burst.on_other_key(self.now) {
            self.insert_paste(t, out);
        }
        self.insert_paste(text, out);
    }

    fn on_mouse(&mut self, m: MouseEvent, out: &mut Vec<Action>) {
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = m.kind == MouseEventKind::ScrollUp;
                self.dirty = true;
                if let Some(ov) = self.overlay.as_mut() {
                    match ov {
                        Overlay::Models(p) => p.move_by(if up { -1 } else { 1 }),
                        Overlay::Sessions(sw) => sw.move_by(if up { -1 } else { 1 }),
                        Overlay::Help { scroll } | Overlay::Text { scroll, .. } | Overlay::Confirm { scroll, .. } => {
                            *scroll = if up { scroll.saturating_sub(3) } else { scroll.saturating_add(3) }
                        }
                        _ => {}
                    }
                    return;
                }
                if self.layout.sidebar.is_some_and(|r| r.contains(pos)) {
                    self.sidebar_scroll = if up { self.sidebar_scroll.saturating_sub(3) } else { self.sidebar_scroll + 3 };
                    return;
                }
                self.scroll_by(if up { 3 } else { -3 });
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.overlay.is_some() {
                    return;
                }
                if self.layout.new_pill.is_some_and(|r| r.contains(pos)) {
                    self.scroll_to_bottom();
                    return;
                }
                // Clicking a tool call or a thought expands / collapses it.
                let area = self.layout.transcript;
                if area.contains(pos)
                    && let Some(st) = self.current_state_mut()
                    && let Some(t) = st.transcript.as_mut()
                    && let Some(hit) = t.hit_test(area, st.scroll, m.column, m.row)
                    && let Some(part) = hit.part
                {
                    if t.toggle_part(hit.message, part) {
                        self.dirty = true;
                    }
                    return;
                }
                if self.layout.sidebar.is_some_and(|r| r.contains(pos))
                    && let Some((_, id)) = self.layout.sidebar_rows.iter().find(|(y, _)| *y == m.row).cloned()
                {
                    self.focus_session(id, out);
                }
            }
            _ => {}
        }
    }

    pub(super) fn update_completion(&mut self, out: &mut Vec<Action>) {
        let prev = self.completion.as_ref().and_then(|c| c.items.get(c.selected)).map(|i| i.label.clone());
        let mut next = self.compute_completion(out);
        if let (Some(c), Some(label)) = (next.as_mut(), prev)
            && let Some(i) = c.items.iter().position(|it| it.label == label)
        {
            c.selected = i;
        }
        self.completion = next;
    }

    fn compute_completion(&mut self, out: &mut Vec<Action>) -> Option<Completion> {
        let ed = &self.composer.editor;
        let text = ed.text().to_owned();
        let cursor = ed.cursor();
        let token_start = ed.token_before_cursor().0;
        if self.completion_dismissed == Some(token_start) {
            return None;
        }
        let token_end = cursor + text[cursor..].find(char::is_whitespace).unwrap_or(text.len() - cursor);
        if text.starts_with('/') && !text.starts_with("//") && cursor > 0 {
            let name_end = text.find(char::is_whitespace).unwrap_or(text.len());
            if cursor <= name_end {
                let prefix = &text[1..cursor];
                let plen = prefix.chars().count();
                let items: Vec<CompItem> = commands::complete(prefix)
                    .into_iter()
                    .map(|c| CompItem {
                        label: format!("/{}", c.name),
                        hint: c.args.to_owned(),
                        detail: c.help.to_owned(),
                        insert: if c.args.is_empty() { format!("/{}", c.name) } else { format!("/{} ", c.name) },
                        positions: if c.name.starts_with(&prefix.to_ascii_lowercase()) { (1..=plen).collect() } else { vec![] },
                        run: !c.needs_arg,
                    })
                    .collect();
                if items.is_empty() {
                    return None;
                }
                return Some(Completion { kind: CompKind::Command, start: 0, end: name_end, items, selected: 0, status: None });
            }
            let cmd = text[1..name_end].to_ascii_lowercase();
            if token_start <= name_end {
                return None;
            }
            let prefix = &text[token_start..cursor];
            let items: Vec<CompItem> = match cmd.as_str() {
                "effort" | "mode" => commands::arg_choices(&cmd)
                    .iter()
                    .filter(|(v, _)| v.starts_with(&prefix.to_ascii_lowercase()))
                    .map(|(v, d)| CompItem {
                        label: (*v).to_owned(),
                        hint: String::new(),
                        detail: (*d).to_owned(),
                        insert: (*v).to_owned(),
                        positions: (0..prefix.chars().count()).collect(),
                        run: true,
                    })
                    .collect(),
                "model" | "models" => {
                    let keys: Vec<String> = self.models.iter().map(|m| m.model_ref().to_string()).collect();
                    crate::fuzzy::rank(prefix, keys.iter().enumerate().map(|(i, k)| (i, k.as_str())), 12)
                        .into_iter()
                        .map(|(i, mm)| {
                            let m = &self.models[i];
                            CompItem {
                                label: keys[i].clone(),
                                hint: String::new(),
                                detail: format!("{} ctx", crate::status::fmt_tokens(m.context_window)),
                                insert: keys[i].clone(),
                                positions: mm.positions,
                                run: true,
                            }
                        })
                        .collect()
                }
                _ => return None,
            };
            if items.is_empty() {
                return None;
            }
            return Some(Completion { kind: CompKind::Arg, start: token_start, end: token_end, items, selected: 0, status: None });
        }
        let (start, q) = mentions::mention_at(ed)?;
        let q = q.to_owned();
        let root = self.session_cwd();
        if !self.file_index.as_ref().is_some_and(|i| i.root == root) {
            if self.file_index_loading.as_deref() != Some(root.as_str()) {
                self.file_index_loading = Some(root.clone());
                out.push(Action::IndexFiles { root });
            }
            return Some(Completion {
                kind: CompKind::File,
                start,
                end: token_end,
                items: vec![],
                selected: 0,
                status: Some("indexing files…".into()),
            });
        }
        let idx = self.file_index.as_mut()?;
        let results = idx.search(&q, 50);
        if results.is_empty() {
            return None;
        }
        let items = results
            .into_iter()
            .map(|(i, m)| {
                let p = idx.path(i).to_owned();
                CompItem { insert: format!("@{p} "), label: p, hint: String::new(), detail: String::new(), positions: m.positions, run: false }
            })
            .collect();
        Some(Completion { kind: CompKind::File, start, end: token_end, items, selected: 0, status: None })
    }
}
