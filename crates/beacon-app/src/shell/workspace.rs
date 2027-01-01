//! Workspace navigation and the focused terminal's status bar.
use super::*;

const VERTICAL: Id = 100;
const COMMANDS: Id = 101;
const AGENTS: Id = 102;
const FOLDER: Id = 103;
const BOTTOM: Id = 104;
const RIGHT: Id = 105;
const DOWN: Id = 106;
const ZOOM: Id = 107;
const SMALLER: Id = 108;
const BIGGER: Id = 109;
const RESET: Id = 110;
const RAIL: Id = 111;
const GRID: Id = 112;
const COMPACT_LIST: Id = 113;
const PICK: Id = 10_000_000;
const WIDTH: f32 = 224.0;
const FOOT: f32 = 32.0;
const HEADER: f32 = 46.0;

pub(super) fn action(id: Id) -> Option<Action> {
    Some(match id {
        VERTICAL => Action::VerticalTabs,
        COMPACT_LIST => Action::TabList,
        COMMANDS => Action::TogglePalette,
        AGENTS => Action::ToggleSidebar,
        FOLDER => Action::CopyDirectory,
        BOTTOM => Action::ScrollBottom,
        RIGHT => Action::SplitRight,
        DOWN => Action::SplitDown,
        ZOOM => Action::ZoomPane,
        SMALLER => Action::FontSmaller,
        BIGGER => Action::FontBigger,
        RESET => Action::FontReset,
        id if id >= PICK => Action::PickPane(id - PICK),
        _ => return None,
    })
}

#[derive(Default)]
pub(super) struct Rail {
    offset: f32,
    limit: f32,
    last: Option<(bool, usize, PaneId, usize, u32)>,
}

impl Shell {
    pub fn toggle_vertical_tabs(&mut self) {
        self.vertical_tabs = self.sidebar || !self.vertical_tabs;
        self.sidebar = false;
    }

    pub fn toggle_agents(&mut self) {
        self.sidebar = !self.sidebar;
    }

    pub fn pick_pane(&mut self, id: PaneId) {
        if let Some(tab) = self.tabs.get_mut(self.active)
            && tab.tree.get(id).is_some()
        {
            tab.zoomed = false;
            self.set_focus(id);
        }
    }

    // Never probe the filesystem in the render loop, especially for network drives.
    pub fn current_directory(&self) -> Option<String> {
        let session = self.tabs.get(self.active)?.session()?;
        session
            .term
            .pwd()
            .and_then(|p| beacon_vt::directory_of(&p))
            .filter(|p| !p.is_empty())
            .or_else(|| (!session.cwd.is_empty()).then(|| session.cwd.clone()))
    }

    pub(super) fn rail_visible(&self) -> bool {
        (self.sidebar || self.vertical_tabs) && self.size.0 as f32 >= 580.0 * self.scale && self.size.1 as f32 >= 260.0 * self.scale
    }

    pub(super) fn scroll_rail(&mut self, rows: f32) -> bool {
        if !self.pointer.is_some_and(|(x, y)| self.frame.rect(RAIL).is_some_and(|r| r.contains(x, y))) {
            return false;
        }
        self.rail.offset = (self.rail.offset - rows * 22.0 * self.scale).clamp(0.0, self.rail.limit);
        true
    }

    pub(super) fn workspace_button(&self, vertical: bool) -> El {
        let (s, t) = (self.scale, &self.theme);
        let glyph = ui::row()
            .w(19.0 * s)
            .h(15.0 * s)
            .pad(5.0 * s, 0.0)
            .radius(3.0 * s)
            .border(1.5 * s, t.accent)
            .child(El::default().w(1.5 * s).h(14.0 * s).bg(t.accent));
        let button = ui::row()
            .id(if self.size.0 as f32 >= 580.0 * s && self.size.1 as f32 >= 260.0 * s { VERTICAL } else { COMPACT_LIST })
            .w(36.0 * s)
            .h(32.0 * s)
            .center()
            .radius(7.0 * s)
            .hover_bg(t.hover_strong)
            .child(glyph);
        if vertical { button.bg(t.selected) } else { button }
    }

    pub(super) fn tool_button(&self, id: Id, glyph: &str) -> El {
        ui::row()
            .id(id)
            .w(34.0 * self.scale)
            .h(32.0 * self.scale)
            .center()
            .radius(7.0 * self.scale)
            .hover_bg(self.theme.hover)
            .hover_fg(self.theme.text)
            .child(self.icon(glyph, 14.0, self.theme.text_dim))
    }

    pub(super) fn commands_button(&self) -> El {
        let (s, t) = (self.scale, &self.theme);
        ui::row()
            .id(COMMANDS)
            .h(28.0 * s)
            .pad(10.0 * s, 0.0)
            .gap(7.0 * s)
            .radius(7.0 * s)
            .bg(t.raised)
            .border(1.0, t.panel_border)
            .hover_bg(t.hover_strong)
            .child(self.icon("\u{E756}", 13.0, t.accent))
            .child(ui::text("Commands", 12.0 * s, t.text))
    }

    fn show_status(&self) -> bool {
        self.config.window.status_bar && self.size.1 as f32 >= 240.0 * self.scale && self.size.0 as f32 >= 400.0 * self.scale
    }

    pub(super) fn rail_tree(&mut self) -> Option<El> {
        if !self.rail_visible() {
            self.rail.last = None;
            return None;
        }
        let (s, t) = (self.scale, &self.theme);
        let room = self.size.1 as f32 - 1.0 - (TITLE_BAR_HEIGHT + HEADER + if self.show_status() { FOOT } else { 0.0 }) * s;
        let header = ui::row().h(HEADER * s).pad(13.0 * s, 0.0).gap(7.0 * s);
        let mut header = header.child(ui::text(if self.sidebar { "Agents" } else { "Workspace" }, 13.5 * s, t.text).bold()).child(ui::spacer());
        let mut items = Vec::new();
        let mut selected = None;
        let mut total = 0.0;
        let mut add = |row: El, h: f32, active: bool| {
            if active {
                selected = Some((total, total + h * s));
            }
            items.push(ui::col().h(h * s).child(row));
            total += h * s;
        };
        if self.sidebar {
            header = header
                .child(
                    ui::row().id(ID_REVIEW_OPEN).h(25.0 * s).pad(7.0 * s, 0.0).radius(5.0 * s).bg(t.raised).hover_bg(t.hover_strong).child(ui::text(
                        "Changes",
                        11.5 * s,
                        t.text,
                    )),
                )
                .child(self.tool_button(ID_AGENT_NEW, "\u{E710}"));
            let agents = self.agents();
            if agents.is_empty() {
                let hint = self.hints.get(&Action::NewAgent).map_or("the + above", String::as_str);
                add(
                    ui::col()
                        .pad(8.0 * s, 8.0 * s)
                        .gap(6.0 * s)
                        .child(ui::text("No agents yet", 13.0 * s, t.text))
                        .child(ui::row().child(ui::text(format!("Start one with {hint}"), 11.5 * s, t.text_dim).truncate())),
                    70.0,
                    false,
                );
            }
            for (n, (index, id, name, status)) in agents.into_iter().enumerate() {
                let active = self.active == index && self.tabs[index].focus == id;
                let (color, detail) = match status {
                    Status::Busy => (t.accent, "Working"),
                    Status::Waiting => (t.waiting, "Waiting for you"),
                    Status::Idle => (t.text_dim, "Idle"),
                };
                let words = ui::col().grow().gap(3.0 * s).child(ui::row().child(ui::text(name, 13.0 * s, t.text).truncate())).child(ui::text(
                    detail,
                    11.0 * s,
                    color,
                ));
                let row = ui::row()
                    .id(ID_AGENT + n as Id)
                    .h(51.0 * s)
                    .pad(12.0 * s, 0.0)
                    .gap(11.0 * s)
                    .radius(8.0 * s)
                    .hover_bg(t.hover)
                    .child(El::default().w(7.0 * s).h(7.0 * s).radius(4.0 * s).bg(color))
                    .child(words);
                add(if active { row.bg(t.selected) } else { row }, 55.0, active);
            }
        } else {
            header = header.child(self.tool_button(ID_TAB_LIST, "\u{E721}")).child(self.tool_button(ID_NEW_TAB, "\u{E710}"));
            for (i, tab) in self.tabs.iter().enumerate() {
                let on = i == self.active;
                let status = tab.status();
                let dot = match status {
                    Status::Waiting => t.waiting,
                    Status::Busy => t.accent,
                    Status::Idle => tab.color.map(ui::rgb).unwrap_or(if on { t.accent } else { t.text_dim }),
                };
                let label = ui::text(tab.title(), 13.0 * s, if on { t.text } else { t.text_dim }).truncate();
                let row = ui::row()
                    .id(ID_TAB + i as Id)
                    .h(36.0 * s)
                    .pad(10.0 * s, 0.0)
                    .gap(10.0 * s)
                    .radius(7.0 * s)
                    .hover_bg(t.hover)
                    .child(El::default().w(7.0 * s).h(7.0 * s).radius(4.0 * s).bg(dot))
                    .child(if on { label.bold() } else { label })
                    .child(ui::spacer())
                    .children(tab.progress().map(|(words, failed)| ui::text(words, 11.0 * s, if failed { t.danger } else { t.text_dim })))
                    .child(
                        ui::row()
                            .id(ID_TAB_CLOSE + i as Id)
                            .w(19.0 * s)
                            .h(19.0 * s)
                            .center()
                            .radius(5.0 * s)
                            .hover_bg(t.hover_strong)
                            .hover_fg(t.text)
                            .child(self.icon("\u{E8BB}", 8.0, t.text_dim)),
                    );
                let split = on && tab.tree.len() > 1;
                add(if on { row.bg(t.selected) } else { row }, 40.0, on && !split);
                if split {
                    for (n, (id, _, pane)) in tab.tree.leaves().into_iter().enumerate() {
                        let focused = tab.focus == id;
                        let title = pane.session.term.title().filter(|v| !v.is_empty()).unwrap_or_else(|| format!("Pane {}", n + 1));
                        let color = if focused { t.accent } else { t.text_dim };
                        let line = ui::row()
                            .id(PICK + id)
                            .h(30.0 * s)
                            .pad(13.0 * s, 0.0)
                            .gap(11.0 * s)
                            .radius(5.0 * s)
                            .hover_bg(t.hover)
                            .child(El::default().w(2.0 * s).h(18.0 * s).bg(if focused { color } else { t.panel_border }))
                            .child(self.icon("\u{E756}", 11.0, color))
                            .child(ui::text(title, 12.0 * s, color).truncate());
                        add(line, 32.0, focused);
                    }
                }
            }
        }
        let key = (self.sidebar, self.active, self.tabs.get(self.active).map_or(0, |t| t.focus), items.len(), room.to_bits());
        self.rail.limit = (total - room).max(0.0);
        if self.rail.last != Some(key) {
            if let Some((top, bottom)) = selected {
                self.rail.offset = self.rail.offset.min(top).max(bottom - room);
            }
            self.rail.last = Some(key);
        }
        self.rail.offset = self.rail.offset.clamp(0.0, self.rail.limit);
        let list = ui::col().grow().pad(8.0 * s, 0.0).scroll(self.rail.offset).children(items);
        let mut side =
            ui::col().w(WIDTH * s - if self.rail.limit > 0.0 { 4.0 * s - 1.0 } else { 0.0 }).fill_h().id(RAIL).bg(t.panel).child(header).child(list);
        if self.rail.limit > 0.0 {
            let h = (room * room / total).max(14.0 * s).min(room);
            let top = (room - h) * self.rail.offset / self.rail.limit;
            let bar = ui::col().w(4.0 * s).child(El::default().h(top)).child(El::default().h(h).radius(2.0 * s).bg(t.hover_strong));
            let track = ui::col().fill_h().bg(t.panel).child(El::default().h(HEADER * s)).child(bar);
            return Some(ui::row().fill_h().child(side).child(track));
        }
        side = ui::row().fill_h().child(side).child(El::default().w(1.0).fill_h().bg(t.panel_border));
        Some(side)
    }

    fn hover_hint(&self) -> Option<String> {
        if self.modal() || self.tab_menu.is_some() || self.tab_drag.is_some() {
            return None;
        }
        let (x, y) = self.pointer?;
        let id = self.frame.hit(x, y)?;
        let (label, command) = match id {
            ID_NEW_TAB => ("New tab", Action::NewTab),
            ID_SETTINGS => ("Settings", Action::ToggleSettings),
            ID_FIND_OPEN => ("Find in this pane", Action::Find),
            ID_TAB_LIST | COMPACT_LIST => ("Search open tabs", Action::TabList),
            COMMANDS => ("Command palette", Action::TogglePalette),
            AGENTS => ("Toggle agents", Action::ToggleSidebar),
            VERTICAL if self.vertical_tabs && !self.sidebar => ("Move tabs to the top", Action::VerticalTabs),
            VERTICAL => ("Show tabs and panes on the left", Action::VerticalTabs),
            FOLDER => ("Click to copy the folder path", Action::CopyDirectory),
            BOTTOM => ("Return to live output", Action::ScrollBottom),
            BIGGER => ("Increase font size", Action::FontBigger),
            SMALLER => ("Decrease font size", Action::FontSmaller),
            RESET => ("Reset font size", Action::FontReset),
            RIGHT => ("Split pane right", Action::SplitRight),
            DOWN => ("Split pane down", Action::SplitDown),
            ZOOM => ("Toggle pane zoom", Action::ZoomPane),
            ID_TAB..ID_TAB_CLOSE => {
                let tab = self.tabs.get((id - ID_TAB) as usize)?;
                return Some(format!("{}   ·   Drag to reorder, middle-click to close, right-click for options", tab.title()));
            }
            _ => return None,
        };
        Some(match self.hints.get(&command) {
            Some(keys) => format!("{label}   ·   {keys}"),
            None => label.to_owned(),
        })
    }

    /// What the status bar says of the work in the focused pane, and
    /// whether it went wrong.
    fn work_words(&self) -> Vec<(String, bool)> {
        let Some(session) = self.tabs.get(self.active).and_then(Tab::session) else { return Vec::new() };
        let exit = session.activity.exit.filter(|code| *code != 0);
        session.activity.progress.and_then(progress_words).into_iter().chain(exit.map(|code| (format!("Exit code {code}"), true))).collect()
    }

    pub(super) fn status_bar(&self) -> Option<El> {
        if !self.show_status() {
            return None;
        }
        let tab = self.tabs.get(self.active)?;
        let session = tab.session()?;
        let (s, t) = (self.scale, &self.theme);
        let width = self.size.0 as f32 / s;
        let button = |id| ui::row().id(id).h(24.0 * s).radius(5.0 * s).pad(7.0 * s, 0.0).gap(6.0 * s).hover_bg(t.hover_strong).hover_fg(t.text);
        let text = |label: &str| ui::text(label, 11.5 * s, t.text_dim);
        let divider = || El::default().w(1.0).h(14.0 * s).bg(t.panel_border);
        let mut row = ui::row().grow().pad(8.0 * s, 0.0).gap(3.0 * s);
        let (state, color) = match session.status {
            Status::Waiting => ("Waiting", t.waiting),
            Status::Busy => ("Working", t.accent),
            Status::Idle => ("Idle", t.text_dim),
        };
        row = row
            .child(button(AGENTS).child(self.icon("\u{E99A}", 12.0, if self.sidebar { t.accent } else { color })).child(text(if self.sidebar {
                "Hide agents"
            } else {
                "Agents"
            })))
            .child(divider());
        let mut place = ui::row().grow().pad(8.0 * s, 0.0).gap(8.0 * s).h(24.0 * s);
        place = place.child(El::default().w(6.0 * s).h(6.0 * s).radius(3.0 * s).bg(color));
        let dir = self.current_directory();
        if dir.is_some() {
            place = place.id(FOLDER).radius(5.0 * s).hover_bg(t.hover).hover_fg(t.text);
        }
        if let Some(hint) = self.hover_hint() {
            place = place.child(ui::text(hint, 11.5 * s, t.text).truncate());
        } else {
            place = place.child(text(dir.as_deref().unwrap_or(state)).truncate_start());
        }
        row = row.child(place);
        // How far the program is that runs here, or how the last one ended
        // where that was not well.
        for (words, failed) in self.work_words() {
            row = row.child(ui::text(words, 11.5 * s, if failed { t.danger } else { t.text_dim })).child(El::default().w(8.0 * s));
        }
        if session.term.scrollbar().is_some_and(|sb| !sb.at_bottom()) {
            row = row.child(button(BOTTOM).bg(t.selected).child(self.icon("\u{E70D}", 9.0, t.accent)).child(ui::text("Latest", 11.5 * s, t.text)));
        }
        if width >= 790.0 {
            row = row.child(El::default().id(GRID).w(72.0 * s).h(22.0 * s)).child(El::default().w(7.0 * s)).child(divider());
        }
        if tab.tree.len() > 1 {
            row = row.child(button(ZOOM).child(text(if tab.zoomed { "Restore" } else { "Zoom" })));
        }
        for (id, label) in [(RIGHT, "right"), (DOWN, "down")] {
            let part = || El::default().bg(t.text_dim).radius(1.0 * s);
            let split = if id == RIGHT {
                ui::row().gap(2.0 * s).children([part().w(6.0 * s).h(11.0 * s), part().w(6.0 * s).h(11.0 * s)])
            } else {
                ui::col().gap(2.0 * s).children([part().w(14.0 * s).h(5.0 * s), part().w(14.0 * s).h(5.0 * s)])
            };
            row = row.child(button(id).child(split).children((width >= 680.0).then(|| text(&format!("Split {label}")))));
        }
        if width >= 560.0 {
            row = row
                .child(divider())
                .child(button(SMALLER).child(self.icon("\u{E738}", 9.0, t.text_dim)))
                .child(button(RESET).child(text(&format!("{} px", self.font_size + self.font_zoom))))
                .child(button(BIGGER).child(self.icon("\u{E710}", 9.0, t.text_dim)));
        }
        Some(ui::col().h(FOOT * s).child(El::default().h(1.0).bg(t.panel_border)).child(row))
    }
}

impl Shell {
    // Pane dimensions are known only after the chrome has been laid out.
    pub(super) fn draw_grid_size(&mut self) {
        let Some(r) = self.frame.rect(GRID) else { return };
        let Some(session) = self.tabs.get(self.active).and_then(Tab::session) else { return };
        let label = format!("{} × {}", session.grid.0, session.grid.1);
        let px = 11.5 * self.scale;
        let (w, h) = self.painter.glyphs.measure(&label, Font::Ui, px, false);
        self.painter.glyphs.push_run(&label, Font::Ui, px, false, r.x + r.w - w, r.y + (r.h - h) / 2.0, self.theme.text_dim, &mut self.chrome);
    }

    pub fn begin_tab_drag(&mut self, index: usize, pos: (f32, f32)) {
        if !self.modal() && self.frame.hit(pos.0, pos.1) == Some(ID_TAB + index as Id) {
            self.tab_drag = self.tabs.get(index).map(|tab| (tab.number, pos));
        }
    }

    fn drop_target(&self) -> Option<(usize, usize, ui::Rect)> {
        let (number, (x, y)) = self.tab_drag?;
        let (px, py) = self.pointer?;
        if self.modal() || (px - x).hypot(py - y) < 6.0 * self.scale {
            return None;
        }
        let source = self.tab_numbered(number)?;
        let id = self.frame.hit(px, py)?;
        let target = match id {
            ID_TAB..ID_TAB_CLOSE => id - ID_TAB,
            ID_TAB_CLOSE..ID_PALETTE_ITEM => id - ID_TAB_CLOSE,
            _ => return None,
        } as usize;
        if source != self.active || source == target || target >= self.tabs.len() {
            return None;
        }
        let rect = self.frame.rect(ID_TAB + target as Id)?;
        Some((source, target, rect))
    }

    pub fn finish_tab_drag(&mut self) -> bool {
        if let Some((from, to, _)) = self.drop_target() {
            let tab = self.tabs.remove(from);
            self.tabs.insert(to, tab);
            self.active = to;
            self.save_layout();
        }
        self.tab_drag.take().is_some()
    }

    pub(super) fn drop_marker(&self) -> Option<ui::Rect> {
        let (from, to, r) = self.drop_target()?;
        let thickness = (2.0 * self.scale).round();
        Some(if self.vertical_tabs && !self.sidebar && self.rail_visible() {
            ui::Rect { y: if from < to { r.y + r.h } else { r.y - thickness }, h: thickness, ..r }
        } else {
            ui::Rect { x: if from < to { r.x + r.w } else { r.x - thickness }, w: thickness, ..r }
        })
    }

    /// A motion event is still delivered to mouse-aware applications. Moving
    /// inside ordinary terminal text alone changes nothing on screen.
    pub fn move_pointer(&mut self, pos: (f32, f32)) -> bool {
        let plain = |at: (f32, f32)| {
            self.pane_rect.contains(at.0, at.1)
                && at.0 < self.pane_rect.x + self.pane_rect.w - BAR_REACH * self.scale
                && self.find_frame.hit(at.0, at.1).is_none()
                && self.notice_frame.hit(at.0, at.1).is_none()
        };
        let moved = self.tab_drag.is_some()
            || self.modal()
            || self.tab_menu.is_some()
            || self.hue_drag
            || self.bar_drag.is_some()
            || self.divider_drag.is_some()
            || self.selecting
            || self.link.is_some()
            || !plain(pos)
            || !self.pointer.is_some_and(plain);
        self.pointer = Some(pos);
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Shell {
        let config = Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = Shell::new(&config, 1.0, Arc::new(|| {}));
        shell.size = (1000, 620);
        shell.new_tab(None);
        shell
    }

    fn layout(shell: &mut Shell) -> ui::Rect {
        let tree = shell.chrome_tree();
        shell.frame = ui::render(&tree, (shell.size.0 as f32, shell.size.1 as f32), None, &mut shell.painter.glyphs, &mut Vec::new());
        shell.frame.slot(ID_PANE).unwrap()
    }

    fn center(shell: &Shell, id: Id) -> (f32, f32) {
        let r = shell.frame.rect(id).unwrap_or_else(|| panic!("missing control {id}"));
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    #[test]
    fn focus_fills_the_window_and_restores_the_existing_layout() {
        let mut shell = window();
        shell.toggle_vertical_tabs();
        shell.split(Dir::Right);
        let before = layout(&mut shell);
        let pane = shell.tabs[0].focus;
        shell.open_find();
        shell.text("query");
        shell.toggle_focus_mode();
        assert!(!shell.finding());
        assert_eq!(layout(&mut shell), ui::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 620.0 });
        assert_eq!(shell.frame.hits().count(), 0);
        assert_eq!(shell.entries("exit focus")[0].action, Action::FocusMode);
        assert_eq!(shell.tabs[0].tree.len(), 2);
        assert_eq!(shell.tabs[0].focus, pane);
        assert!(!shell.config.window.focus_mode);
        shell.toggle_focus_mode();
        assert_eq!(layout(&mut shell), before);
        assert_eq!(shell.tabs[0].find().unwrap().input.text(), "query");
    }

    #[test]
    fn launch_preference_does_not_override_the_running_window() {
        let mut shell = window();
        let mut config = shell.config.clone();
        config.window.focus_mode = true;
        shell.apply_config(&config, false);
        assert!(!shell.focus_mode);
        let mut launched = Shell::new(&config, 1.0, Arc::new(|| {}));
        assert!(launched.focus_mode);
        launched.toggle_focus_mode();
        launched.apply_config(&config, false);
        assert!(!launched.focus_mode);
    }

    #[test]
    fn vertical_tabs_and_status_controls_follow_the_active_pane() {
        let mut shell = window();
        let wide = layout(&mut shell);
        shell.toggle_vertical_tabs();
        let first = shell.tabs[0].focus;
        shell.split(Dir::Right);
        let narrow = layout(&mut shell);
        assert!(narrow.x >= WIDTH && narrow.w < wide.w);
        for (id, action) in [
            (PICK + first, Action::PickPane(first)),
            (RIGHT, Action::SplitRight),
            (DOWN, Action::SplitDown),
            (ZOOM, Action::ZoomPane),
            (BIGGER, Action::FontBigger),
            (COMMANDS, Action::TogglePalette),
        ] {
            let (x, y) = center(&shell, id);
            assert_eq!(shell.action_at(x, y), Some(action));
        }
        shell.toggle_zoom();
        shell.pick_pane(first);
        assert_eq!(shell.tabs[0].focus, first);
        assert!(!shell.tabs[0].zoomed);
        shell.active_session().unwrap().term.write(b"\x1b]7;file:///C:/project/demo\x07");
        assert!(shell.current_directory().unwrap().ends_with("project/demo"));
        layout(&mut shell);
        let (x, y) = center(&shell, FOLDER);
        assert_eq!(shell.action_at(x, y), Some(Action::CopyDirectory));
        shell.config.window.status_bar = false;
        assert_eq!(layout(&mut shell).h, narrow.h + FOOT);
        assert!(shell.frame.rect(FOLDER).is_none());
        shell.size = (480, 340);
        assert_eq!(layout(&mut shell).x, 0.0);
        shell.size = (1000, 620);
        assert_eq!(layout(&mut shell).x, narrow.x);
    }

    #[test]
    fn a_tab_and_the_status_bar_tell_how_far_the_work_is_and_how_it_ended() {
        let mut shell = window();
        shell.split(Dir::Right);
        let say = |shell: &mut Shell, pane: usize, bytes: &[u8]| {
            let mut panes = shell.tabs[0].tree.leaves_mut();
            let session = &mut panes[pane].2.session;
            session.tracker.output(bytes, std::time::Instant::now());
            session.activity = session.tracker.activity().clone();
        };
        assert_eq!((shell.tabs[0].progress(), shell.work_words()), (None, vec![]));
        // The one with the most left to do speaks for the tab; the status
        // bar is of the focused pane, the second.
        say(&mut shell, 0, b"\x1b]9;4;1;20\x07");
        say(&mut shell, 1, b"\x1b]9;4;1;60\x07");
        assert_eq!(shell.tabs[0].progress(), Some(("20%".into(), false)));
        assert_eq!(shell.work_words(), [("60%".to_string(), false)]);
        say(&mut shell, 1, b"\x1b]9;4;2;60\x07");
        assert_eq!(shell.tabs[0].progress(), Some(("failed 60%".into(), true)));
        say(&mut shell, 1, b"\x1b]9;4;3\x07");
        assert_eq!(shell.work_words(), [], "it does not say how far");
        // A command that ends well leaves nothing behind, another its code
        // until the next begins.
        say(&mut shell, 1, b"\x1b]133;C\x07\x1b]133;D;0\x07");
        assert_eq!(shell.work_words(), []);
        say(&mut shell, 1, b"\x1b]133;C\x07\x1b]133;D;3\x07");
        assert_eq!(shell.work_words(), [("Exit code 3".to_string(), true)]);
        layout(&mut shell);
        shell.toggle_vertical_tabs();
        layout(&mut shell);
        say(&mut shell, 1, b"\x1b]133;C\x07");
        assert_eq!(shell.work_words(), []);
    }

    #[test]
    fn scrolling_the_sidebar_keeps_the_terminal_still() {
        let mut shell = window();
        shell.size = (710, 270);
        shell.toggle_vertical_tabs();
        for _ in 0..4 {
            shell.new_tab(None);
        }
        layout(&mut shell);
        assert!(shell.frame.rect(ID_TAB + 4).is_some());
        assert!(shell.rail.offset > 0.0);
        shell.pointer = Some((24.0, 168.0));
        shell.wheel(10.0, 0);
        layout(&mut shell);
        assert_eq!(shell.rail.offset, 0.0);
        assert_eq!(shell.active, 4);
        assert!(shell.frame.rect(ID_TAB).is_some());
        assert_eq!(shell.wheel_rest, 0.0);
    }

    #[test]
    fn no_two_tabs_share_a_number_and_a_held_divider_stays_with_its_tab() {
        let mut shell = window();
        shell.new_tab(None);
        shell.new_tab(None);
        // As a saved layout and a pane it does not mention can leave them.
        (shell.tabs[0].number, shell.tabs[2].number) = (1, 1);
        shell.unique_numbers();
        let numbers: Vec<usize> = shell.tabs.iter().map(|t| t.number).collect();
        assert_eq!((numbers[0], numbers[1]), (1, 2));
        assert!(numbers[2] > 2 && shell.next_number > numbers[2]);
        assert_eq!(shell.tab_numbered(numbers[2]), Some(2), "the menu of the third tab is the third tab's");
        // A divider held in one tab moves none in the tab gone to.
        shell.select(0);
        shell.split(Dir::Right);
        let area = layout(&mut shell);
        shell.tabs[0].tree.layout(area, 1.0);
        let divider = shell.tabs[0].tree.dividers()[0];
        shell.pointer = Some((divider.rect.x + divider.rect.w / 2.0, divider.rect.y + divider.rect.h / 2.0));
        shell.mouse(beacon_vt::MouseAction::Press, Some(beacon_vt::MouseButton::Left), 0);
        assert!(shell.divider_drag.is_some());
        shell.select(1);
        shell.mouse(beacon_vt::MouseAction::Motion, None, 0);
        assert!(shell.divider_drag.is_none());
        // A release that comes twice leaves no button held.
        shell.mouse(beacon_vt::MouseAction::Release, Some(beacon_vt::MouseButton::Left), 0);
        shell.mouse(beacon_vt::MouseAction::Release, Some(beacon_vt::MouseButton::Left), 0);
        assert_eq!(shell.buttons_down, 0);
    }

    #[test]
    fn dragging_tabs_keeps_the_shell_and_its_focus_in_both_orientations() {
        let mut shell = window();
        shell.new_tab(None);
        let original = shell.tabs[0].focus;
        for (from, to) in [(0, 1), (1, 0)] {
            shell.select(from);
            layout(&mut shell);
            shell.begin_tab_drag(from, center(&shell, ID_TAB + from as Id));
            shell.pointer = Some(center(&shell, ID_TAB + to as Id));
            assert!(shell.drop_marker().is_some());
            assert!(shell.finish_tab_drag());
            assert_eq!(shell.active, to);
            assert_eq!(shell.tabs[to].focus, original);
            shell.toggle_vertical_tabs();
        }
        // A middle click finds the tab on its name and on its button, in
        // both orientations, and nothing under a menu or off the tabs.
        for _ in 0..2 {
            let pane = layout(&mut shell);
            shell.pointer = Some(center(&shell, ID_TAB + 1));
            assert_eq!(shell.tab_at_pointer(), Some(1));
            if let Some(r) = shell.frame.rect(ID_TAB_CLOSE + 1) {
                shell.pointer = Some((r.x + r.w / 2.0, r.y + r.h / 2.0));
                assert_eq!(shell.tab_at_pointer(), Some(1));
            }
            assert!(shell.tab_menu_at_pointer());
            assert_eq!(shell.tab_at_pointer(), None);
            shell.close_tab_menu();
            shell.pointer = Some((pane.x + pane.w / 2.0, pane.y + pane.h / 2.0));
            assert_eq!(shell.tab_at_pointer(), None);
            shell.toggle_vertical_tabs();
        }
        shell.pane_rect = layout(&mut shell);
        shell.pointer = None;
        assert!(shell.move_pointer((40.0, 220.0)));
        assert!(!shell.move_pointer((45.0, 222.0)));
        assert!(shell.move_pointer((50.0, 10.0)));
    }
}
