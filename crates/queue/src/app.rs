//! The queue popup: a pure state machine (`App`) plus a ratatui view. `popup` runs it on the
//! terminal; the `frame` example renders one frame to a test backend.
use crate::{Filter, Item, QueueClient};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame,
};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Normal,
    /// Typing the text for `edit` or `respond`.
    Input { verb: &'static str, buf: String },
    Help,
}

pub struct App {
    pub items: Vec<Item>,
    pub cursor: usize,
    pub selected: HashSet<String>,
    mode: Mode,
    pub status: String,
    pub done: bool,
}

/// Effect of one key, for the caller (the loop only needs `done`).
pub type Effect = ();

impl App {
    pub fn new(items: Vec<Item>) -> Self {
        Self { items, cursor: 0, selected: HashSet::new(), mode: Mode::Normal, status: String::new(), done: false }
    }

    pub fn open_help(&mut self) {
        self.mode = Mode::Help;
    }

    fn current(&self) -> Option<&Item> {
        self.items.get(self.cursor)
    }

    fn resolve(&mut self, q: &dyn QueueClient, id: &str, action: &str) -> Result<()> {
        q.answer(id, action)?;
        self.items.retain(|i| i.id != id);
        self.selected.remove(id);
        if self.cursor >= self.items.len() {
            self.cursor = self.items.len().saturating_sub(1);
        }
        self.status = format!("{id}: {action}");
        Ok(())
    }

    pub fn handle_key(&mut self, key: KeyEvent, q: &dyn QueueClient) -> Result<Effect> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }
        match self.mode.clone() {
            Mode::Help => {
                if matches!(key.code, KeyCode::Char('?' | 'q') | KeyCode::Esc | KeyCode::Enter) {
                    self.mode = Mode::Normal;
                }
            }
            Mode::Input { verb, mut buf } => match key.code {
                KeyCode::Esc => {
                    self.mode = Mode::Normal;
                    self.status = "cancelled".into();
                }
                KeyCode::Enter => {
                    self.mode = Mode::Normal;
                    if let Some(id) = self.current().map(|i| i.id.clone()) {
                        self.resolve(q, &id, &format!("{verb}:{buf}"))?;
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                    self.mode = Mode::Input { verb, buf };
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    buf.push(c);
                    self.mode = Mode::Input { verb, buf };
                }
                _ => {}
            },
            Mode::Normal => self.normal_key(key, q)?,
        }
        Ok(())
    }

    fn normal_key(&mut self, key: KeyEvent, q: &dyn QueueClient) -> Result<()> {
        let id = self.current().map(|i| i.id.clone());
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.done = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.done = true,
            KeyCode::Char('j') | KeyCode::Down => {
                if self.cursor + 1 < self.items.len() {
                    self.cursor += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Char(' ') => {
                if let Some(id) = id {
                    if !self.selected.remove(&id) {
                        self.selected.insert(id);
                    }
                    if self.cursor + 1 < self.items.len() {
                        self.cursor += 1;
                    }
                }
            }
            KeyCode::Char('A') => {
                // batch accept: the selection, or the current item when nothing is selected
                let ids: Vec<String> = if self.selected.is_empty() {
                    id.into_iter().collect()
                } else {
                    self.items.iter().filter(|i| self.selected.contains(&i.id)).map(|i| i.id.clone()).collect()
                };
                let n = ids.len();
                for i in ids {
                    q.answer(&i, "accept")?;
                    self.items.retain(|x| x.id != i);
                    self.selected.remove(&i);
                }
                self.cursor = self.cursor.min(self.items.len().saturating_sub(1));
                self.status = format!("accepted {n}");
            }
            KeyCode::Char('a') => {
                if let Some(id) = id {
                    self.resolve(q, &id, "accept")?;
                }
            }
            KeyCode::Char('x') => {
                if let Some(id) = id {
                    self.resolve(q, &id, "ignore")?;
                }
            }
            KeyCode::Char('e') => {
                if let Some(i) = self.current() {
                    self.mode = Mode::Input { verb: "edit", buf: i.body.clone() };
                }
            }
            KeyCode::Char('r') => {
                if self.current().is_some() {
                    self.mode = Mode::Input { verb: "respond", buf: String::new() };
                }
            }
            KeyCode::Char(c @ '1'..='6') => {
                let n = c as usize - '0' as usize;
                if let Some(i) = self.current() {
                    if n <= i.options.len() {
                        let id = i.id.clone();
                        self.resolve(q, &id, &format!("choose:{n}"))?;
                    } else {
                        self.status = format!("no option {n}");
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn render(&self, f: &mut Frame) {
        let area = f.area();
        let rows = Layout::vertical([Constraint::Min(3), Constraint::Length(3)]).split(area);
        let cols = Layout::horizontal([Constraint::Percentage(42), Constraint::Percentage(58)]).split(rows[0]);

        let title = format!(" queue ({} open, {} selected) ", self.items.len(), self.selected.len());
        let list_items: Vec<ListItem> = self
            .items
            .iter()
            .map(|i| {
                let mark = if self.selected.contains(&i.id) { "[x]" } else { "[ ]" };
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{mark} ")),
                    Span::styled(format!("{:<8} ", i.kind), Style::default().add_modifier(Modifier::DIM)),
                    Span::raw(format!("{}: {}", i.agent, i.title)),
                ]))
            })
            .collect();
        let mut st = ListState::default();
        if !self.items.is_empty() {
            st.select(Some(self.cursor));
        }
        f.render_stateful_widget(
            List::new(list_items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_symbol("> ")
                .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
            cols[0],
            &mut st,
        );

        let detail: Vec<Line> = match self.current() {
            None => vec![Line::from("Nothing waiting.")],
            Some(i) => {
                let mut v = vec![
                    Line::styled(i.title.clone(), Style::default().add_modifier(Modifier::BOLD)),
                    Line::from(format!("{} / {} / {}", i.kind, i.agent, i.ts)),
                    Line::from(""),
                    Line::from(i.body.clone()),
                ];
                if !i.options.is_empty() {
                    v.push(Line::from(""));
                    for (n, o) in i.options.iter().take(6).enumerate() {
                        v.push(Line::from(format!("  {}  {o}", n + 1)));
                    }
                }
                v
            }
        };
        f.render_widget(
            Paragraph::new(detail).wrap(Wrap { trim: false }).block(Block::default().borders(Borders::ALL).title(" detail ")),
            cols[1],
        );

        let (text, title) = match &self.mode {
            Mode::Input { verb, buf } => (format!("{buf}_"), format!(" {verb} (enter sends, esc cancels) ")),
            _ if !self.status.is_empty() => (self.status.clone(), " status ".to_string()),
            _ => ("j/k move  a accept  e edit  r respond  x ignore  1-6 pick  space sel  A batch  ? help  q quit".into(), " keys ".to_string()),
        };
        f.render_widget(Paragraph::new(text).block(Block::default().borders(Borders::ALL).title(title)), rows[1]);

        if self.mode == Mode::Help {
            let w = area.width.min(54);
            let h = area.height.min(14);
            let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
            f.render_widget(Clear, r);
            let help = [
                "j / k      move",
                "a          accept",
                "e          edit (type, enter sends)",
                "r          respond (type, enter sends)",
                "x          ignore",
                "1-6        choose option",
                "space      select / unselect",
                "shift+a    accept all selected",
                "?          this help",
                "q / esc    close",
            ];
            f.render_widget(
                Paragraph::new(help.iter().map(|s| Line::from(*s)).collect::<Vec<_>>())
                    .block(Block::default().borders(Borders::ALL).title(" help ")),
                r,
            );
        }
    }
}

/// Run the popup on the terminal until `q`/esc. Needs a TTY.
pub fn popup(q: &dyn QueueClient) -> Result<()> {
    let mut app = App::new(q.list(&Filter::default())?);
    let mut term = ratatui::init();
    let res = (|| -> Result<()> {
        while !app.done {
            term.draw(|f| app.render(f))?;
            if let Event::Key(k) = event::read()? {
                app.handle_key(k, q)?;
            }
        }
        Ok(())
    })();
    ratatui::restore();
    res
}
