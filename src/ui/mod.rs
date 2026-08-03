use colored::Colorize;
use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap},
    Frame, Terminal,
};
use std::io::{self, stdout};
use std::time::Duration;

use crate::backend::{InstallResult, Package};

/// Delete the trailing word of `query` (whitespace-delimited, fzf-style).
fn delete_word(query: &mut String) {
    while query.ends_with(char::is_whitespace) {
        query.pop();
    }
    while query
        .chars()
        .last()
        .is_some_and(|c| !c.is_whitespace())
    {
        query.pop();
    }
}

/// Compact human count: 23892 -> "23.9k", 1200000 -> "1.2M".
fn fmt_count(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{:.1}M", n / 1_000_000.0)
    } else if n >= 10_000.0 {
        format!("{:.0}k", n / 1_000.0)
    } else if n >= 1_000.0 {
        format!("{:.1}k", n / 1_000.0)
    } else {
        format!("{:.0}", n)
    }
}

/// Safely truncate a string to a maximum number of characters (not bytes)
fn truncate_str(s: &str, max_chars: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{}...", truncated)
    }
}

pub struct FuzzyFinder {
    packages: Vec<Package>,
    filtered: Vec<usize>,
    query: String,
    cursor: usize,
    selected: Vec<usize>,
    list_state: ListState,
}

impl FuzzyFinder {
    pub fn new(packages: Vec<Package>) -> Self {
        let filtered: Vec<usize> = (0..packages.len()).collect();
        let mut list_state = ListState::default();
        if !filtered.is_empty() {
            list_state.select(Some(0));
        }

        Self {
            packages,
            filtered,
            query: String::new(),
            cursor: 0,
            selected: Vec::new(),
            list_state,
        }
    }

    fn filter(&mut self) {
        let query_lower = self.query.to_lowercase();

        if query_lower.is_empty() {
            self.filtered = (0..self.packages.len()).collect();
        } else {
            self.filtered = self
                .packages
                .iter()
                .enumerate()
                .filter(|(_, pkg)| {
                    let name_match = pkg.name.to_lowercase().contains(&query_lower);
                    let desc_match = pkg
                        .description
                        .as_ref()
                        .map(|d| d.to_lowercase().contains(&query_lower))
                        .unwrap_or(false);
                    name_match || desc_match
                })
                .map(|(i, _)| i)
                .collect();
        }

        // Reset cursor if out of bounds
        if self.cursor >= self.filtered.len() {
            self.cursor = self.filtered.len().saturating_sub(1);
        }
        self.list_state.select(if self.filtered.is_empty() {
            None
        } else {
            Some(self.cursor)
        });
    }

    fn toggle_selection(&mut self) {
        if let Some(&idx) = self.filtered.get(self.cursor) {
            if let Some(pos) = self.selected.iter().position(|&x| x == idx) {
                self.selected.remove(pos);
            } else {
                self.selected.push(idx);
            }
        }
    }

    fn move_up(&mut self) {
        if !self.filtered.is_empty() {
            self.cursor = self.cursor.saturating_sub(1);
            self.list_state.select(Some(self.cursor));
        }
    }

    fn move_down(&mut self) {
        if !self.filtered.is_empty() && self.cursor < self.filtered.len() - 1 {
            self.cursor += 1;
            self.list_state.select(Some(self.cursor));
        }
    }

    pub fn get_selected_packages(&self) -> Vec<Package> {
        self.selected
            .iter()
            .filter_map(|&idx| self.packages.get(idx).cloned())
            .collect()
    }

    pub fn run(mut self) -> io::Result<Vec<Package>> {
        enable_raw_mode()?;
        let mut stdout = stdout();
        execute!(stdout, EnterAlternateScreen)?;

        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        let result = self.run_loop(&mut terminal);

        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;

        result
    }

    fn run_loop(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    ) -> io::Result<Vec<Package>> {
        loop {
            terminal.draw(|f| self.render(f))?;

            if event::poll(Duration::from_millis(100))? {
                if let Event::Key(key) = event::read()? {
                    match key.code {
                        KeyCode::Esc => {
                            return Ok(vec![]);
                        }
                        KeyCode::Enter => {
                            // If nothing selected, select current item
                            if self.selected.is_empty() {
                                if let Some(&idx) = self.filtered.get(self.cursor) {
                                    self.selected.push(idx);
                                }
                            }
                            return Ok(self.get_selected_packages());
                        }
                        KeyCode::Tab | KeyCode::Char(' ') => {
                            self.toggle_selection();
                            self.move_down();
                        }
                        KeyCode::Up | KeyCode::BackTab => {
                            self.move_up();
                        }
                        KeyCode::Down => {
                            self.move_down();
                        }
                        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            self.move_up();
                        }
                        KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            self.move_down();
                        }
                        KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            // Select all filtered
                            for &idx in &self.filtered {
                                if !self.selected.contains(&idx) {
                                    self.selected.push(idx);
                                }
                            }
                        }
                        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            return Ok(vec![]);
                        }
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            self.query.clear();
                            self.filter();
                        }
                        KeyCode::Char('w') | KeyCode::Char('h')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            delete_word(&mut self.query);
                            self.filter();
                        }
                        KeyCode::Backspace
                            if key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            delete_word(&mut self.query);
                            self.filter();
                        }
                        KeyCode::Backspace => {
                            self.query.pop();
                            self.filter();
                        }
                        KeyCode::Char(c)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            self.query.push(c);
                            self.filter();
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn render(&mut self, f: &mut Frame) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // prompt
                Constraint::Length(1), // separator
                Constraint::Min(3),    // list
                Constraint::Length(1), // footer
            ])
            .split(f.area());

        // Prompt with right-aligned counts overlaid on the same line.
        let prompt = Line::from(vec![
            Span::styled(
                " ❯ ",
                Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                self.query.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled("▏", Style::default().fg(Color::DarkGray)),
        ]);
        f.render_widget(Paragraph::new(prompt), chunks[0]);
        let counts = Paragraph::new(format!(
            "{}/{} · {} selected ",
            self.filtered.len(),
            self.packages.len(),
            self.selected.len()
        ))
        .style(Style::default().fg(Color::DarkGray))
        .alignment(Alignment::Right);
        f.render_widget(counts, chunks[0]);

        render_separator(f, chunks[1]);

        // Package list
        let items: Vec<ListItem> = self
            .filtered
            .iter()
            .enumerate()
            .map(|(display_idx, &pkg_idx)| {
                let pkg = &self.packages[pkg_idx];
                let is_selected = self.selected.contains(&pkg_idx);
                let is_cursor = display_idx == self.cursor;

                let mut spans = vec![
                    Span::styled(
                        if is_cursor { " ❯ " } else { "   " },
                        Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        if is_selected { "● " } else { "  " },
                        Style::default().fg(Color::Green),
                    ),
                    Span::styled(
                        pkg.name.clone(),
                        Style::default()
                            .fg(if is_cursor { Color::White } else { Color::Cyan })
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if pkg.version != "latest" {
                    spans.push(Span::styled(
                        format!("  {}", pkg.version),
                        Style::default().fg(Color::DarkGray),
                    ));
                }
                if let Some(votes) = pkg.extra.aur_votes {
                    spans.push(Span::styled(
                        format!("  ▲ {}", fmt_count(votes as f64)),
                        Style::default().fg(Color::DarkGray),
                    ));
                }
                if pkg.extra.out_of_date.is_some() {
                    spans.push(Span::styled("  !", Style::default().fg(Color::Yellow)));
                }
                let desc = pkg.description.as_deref().unwrap_or("");
                if !desc.is_empty() {
                    spans.push(Span::styled(
                        format!("  {}", truncate_str(desc, 50)),
                        Style::default().fg(Color::DarkGray),
                    ));
                }

                ListItem::new(Line::from(spans))
            })
            .collect();

        let list = List::new(items).highlight_style(
            Style::default()
                .bg(Color::Rgb(40, 40, 55))
                .add_modifier(Modifier::BOLD),
        );

        f.render_stateful_widget(list, chunks[2], &mut self.list_state);

        let help = Paragraph::new(" space select · ctrl+a all · enter confirm · esc cancel")
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(help, chunks[3]);
    }
}

pub struct LiveSearcher {
    query: String,
    results: Vec<Package>,
    suggestions: Vec<Package>,
    cursor: usize,
    selected: Vec<usize>,
    list_state: ListState,
    loading: bool,
    spinner: usize,
    error: Option<String>,
    pm_name: String,
}

impl LiveSearcher {
    pub fn new(pm_name: &str) -> Self {
        Self {
            query: String::new(),
            results: Vec::new(),
            suggestions: Vec::new(),
            cursor: 0,
            selected: Vec::new(),
            list_state: ListState::default(),
            loading: false,
            spinner: 0,
            error: None,
            pm_name: pm_name.to_string(),
        }
    }

    /// Install real search results, replacing any suggestions.
    pub fn set_results(&mut self, results: Vec<Package>) {
        self.results = results;
        self.suggestions.clear();
        self.error = None;
        self.reset_cursor(!self.results.is_empty());
        self.loading = false;
    }

    /// Show placeholder suggestions (before a query, or while < 2 chars).
    pub fn show_suggestions(&mut self, suggestions: Vec<Package>) {
        self.results.clear();
        self.suggestions = suggestions;
        self.error = None;
        self.reset_cursor(!self.suggestions.is_empty());
    }

    fn reset_cursor(&mut self, has_items: bool) {
        self.cursor = 0;
        self.selected.clear();
        self.list_state.select(if has_items { Some(0) } else { None });
    }

    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Advance the spinner animation one frame (driven by the event-loop tick).
    pub fn tick_spinner(&mut self) {
        self.spinner = self.spinner.wrapping_add(1);
    }

    pub fn set_error(&mut self, msg: String) {
        self.error = Some(msg);
        self.loading = false;
    }

    pub fn get_query(&self) -> &str {
        &self.query
    }

    fn is_query_too_short(&self) -> bool {
        !self.query.is_empty() && self.query.len() < 2
    }

    /// The list currently being shown (results take precedence over suggestions).
    fn active(&self) -> &[Package] {
        if !self.results.is_empty() {
            &self.results
        } else {
            &self.suggestions
        }
    }

    fn toggle_selection(&mut self) {
        if self.cursor < self.active().len() {
            if let Some(pos) = self.selected.iter().position(|&x| x == self.cursor) {
                self.selected.remove(pos);
            } else {
                self.selected.push(self.cursor);
            }
        }
    }

    fn move_up(&mut self) {
        if !self.active().is_empty() {
            self.cursor = self.cursor.saturating_sub(1);
            self.list_state.select(Some(self.cursor));
        }
    }

    fn move_down(&mut self) {
        let len = self.active().len();
        if len > 0 && self.cursor + 1 < len {
            self.cursor += 1;
            self.list_state.select(Some(self.cursor));
        }
    }

    fn page(&mut self, delta: isize) {
        let len = self.active().len();
        if len == 0 {
            return;
        }
        let next = (self.cursor as isize)
            .saturating_add(delta)
            .clamp(0, len as isize - 1);
        self.cursor = next as usize;
        self.list_state.select(Some(self.cursor));
    }

    pub fn get_selected_packages(&self) -> Vec<Package> {
        let packages = self.active();
        self.selected
            .iter()
            .filter_map(|&idx| packages.get(idx).cloned())
            .collect()
    }

    pub fn get_current_package(&self) -> Option<Package> {
        self.active().get(self.cursor).cloned()
    }

    pub fn handle_key(&mut self, key: event::KeyEvent) -> Option<SearchAction> {
        match key.code {
            KeyCode::Esc => Some(SearchAction::Quit),
            KeyCode::Enter => {
                if self.selected.is_empty() {
                    if let Some(pkg) = self.get_current_package() {
                        return Some(SearchAction::Install(vec![pkg]));
                    }
                }
                let selected = self.get_selected_packages();
                if selected.is_empty() {
                    None
                } else {
                    Some(SearchAction::Install(selected))
                }
            }
            KeyCode::Tab | KeyCode::Char(' ') if !self.active().is_empty() => {
                self.toggle_selection();
                self.move_down();
                None
            }
            KeyCode::BackTab if !self.active().is_empty() => {
                self.toggle_selection();
                self.move_up();
                None
            }
            KeyCode::Up => {
                self.move_up();
                None
            }
            KeyCode::Down => {
                self.move_down();
                None
            }
            KeyCode::PageUp => {
                self.page(-10);
                None
            }
            KeyCode::PageDown => {
                self.page(10);
                None
            }
            KeyCode::Home => {
                self.page(isize::MIN + 1);
                None
            }
            KeyCode::End => {
                self.page(isize::MAX);
                None
            }
            KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_up();
                None
            }
            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_down();
                None
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Toggle: select everything, or clear if everything is selected.
                let len = self.active().len();
                if self.selected.len() == len {
                    self.selected.clear();
                } else {
                    self.selected = (0..len).collect();
                }
                None
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.clear();
                None
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                delete_word(&mut self.query);
                None
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(SearchAction::Quit)
            }
            // Ctrl+Backspace arrives as Backspace+CONTROL (kitty protocol) or
            // as Char('h')+CONTROL in legacy terminals.
            KeyCode::Backspace
                if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                delete_word(&mut self.query);
                None
            }
            KeyCode::Char('h') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                delete_word(&mut self.query);
                None
            }
            KeyCode::Backspace => {
                self.query.pop();
                None
            }
            // Guard: an unhandled ctrl/alt chord must never type its letter.
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query.push(c);
                None
            }
            _ => None,
        }
    }

    pub fn render(&mut self, f: &mut Frame) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // prompt
                Constraint::Length(1), // separator
                Constraint::Min(3),    // body: list + details
                Constraint::Length(1), // footer
            ])
            .split(f.area());

        self.render_prompt(f, chunks[0]);
        render_separator(f, chunks[1]);

        // Split the body into a results list and a details pane.
        let body = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(chunks[2]);

        self.render_list(f, body[0]);
        self.render_details(f, body[1]);
        self.render_footer(f, chunks[3]);
    }

    fn render_prompt(&self, f: &mut Frame, area: ratatui::layout::Rect) {
        let prompt = Line::from(vec![
            Span::styled(
                " ❯ ",
                Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                self.query.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled("▏", Style::default().fg(Color::DarkGray)),
        ]);
        f.render_widget(Paragraph::new(prompt), area);

        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        let count = self.active().len();
        let status = if self.loading {
            format!("{} searching", FRAMES[self.spinner % FRAMES.len()])
        } else if self.error.is_some() {
            "error".to_string()
        } else if self.results.is_empty() && !self.suggestions.is_empty() {
            format!("{count} suggested")
        } else if self.query.len() >= 2 {
            format!("{count} results")
        } else {
            "type to search".to_string()
        };
        // Overlaid right-aligned status; only the status cells are written, so
        // it coexists with the prompt in the same one-line area.
        let right = Paragraph::new(format!("{status} · {} ⚡ ", self.pm_name))
            .style(Style::default().fg(Color::DarkGray))
            .alignment(Alignment::Right);
        f.render_widget(right, area);
    }

    fn render_list(&mut self, f: &mut Frame, area: ratatui::layout::Rect) {
        // Clone the active slice so no immutable borrow of `self` is held while
        // we later take `&mut self.list_state` for the stateful render.
        let packages: Vec<Package> = self.active().to_vec();

        let items: Vec<ListItem> = if let Some(err) = &self.error {
            vec![
                ListItem::new(format!("   ✗ {}", err)).style(Style::default().fg(Color::Red)),
                ListItem::new("   check your connection, or try another backend (esc quits)")
                    .style(Style::default().fg(Color::DarkGray)),
            ]
        } else if self.is_query_too_short() && packages.is_empty() {
            vec![ListItem::new("   keep typing (min 2 chars)…")
                .style(Style::default().fg(Color::DarkGray))]
        } else if packages.is_empty() && self.loading {
            vec![ListItem::new("   searching…").style(Style::default().fg(Color::DarkGray))]
        } else if packages.is_empty() && !self.query.is_empty() {
            vec![ListItem::new(format!("   no matches for '{}'", self.query))
                .style(Style::default().fg(Color::DarkGray))]
        } else {
            packages
                .iter()
                .enumerate()
                .map(|(idx, pkg)| self.render_row(idx, pkg))
                .collect()
        };

        let list = List::new(items).highlight_style(
            Style::default()
                .bg(Color::Rgb(40, 40, 55))
                .add_modifier(Modifier::BOLD),
        );

        f.render_stateful_widget(list, area, &mut self.list_state);
    }

    fn render_row(&self, idx: usize, pkg: &Package) -> ListItem<'static> {
        let is_selected = self.selected.contains(&idx);
        let is_cursor = idx == self.cursor;

        let mut spans = vec![
            Span::styled(
                if is_cursor { " ❯ " } else { "   " },
                Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if is_selected { "● " } else { "  " },
                Style::default().fg(Color::Green),
            ),
        ];

        // Name, with the matched slice of the query highlighted.
        spans.extend(highlight_match(&pkg.name, &self.query, is_cursor));
        // "latest" is a placeholder, not a version — showing it is just noise.
        if pkg.version != "latest" {
            spans.push(Span::styled(
                format!("  {}", pkg.version),
                Style::default().fg(Color::DarkGray),
            ));
        }

        // A space after ★/▲ keeps digits readable in terminals that render
        // these ambiguous-width glyphs two cells wide.
        if let Some(votes) = pkg.extra.aur_votes {
            spans.push(Span::styled(
                format!("  ▲ {}", fmt_count(votes as f64)),
                Style::default().fg(Color::DarkGray),
            ));
        } else if pkg.popularity > 0.0 {
            spans.push(Span::styled(
                format!("  ★ {}", fmt_count(pkg.popularity)),
                Style::default().fg(Color::DarkGray),
            ));
        }
        if pkg.installed {
            spans.push(Span::styled("  ✓", Style::default().fg(Color::Green)));
        }
        if pkg.extra.out_of_date.is_some() {
            spans.push(Span::styled("  !", Style::default().fg(Color::Yellow)));
        }

        ListItem::new(Line::from(spans))
    }

    fn render_details(&self, f: &mut Frame, area: ratatui::layout::Rect) {
        let block = Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(Color::Rgb(60, 60, 70)));

        let Some(pkg) = self.get_current_package() else {
            let empty = Paragraph::new(" nothing selected")
                .style(Style::default().fg(Color::DarkGray))
                .block(block);
            f.render_widget(empty, area);
            return;
        };

        let mut header = vec![
            Span::raw(" "),
            Span::styled(
                pkg.name.clone(),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
        ];
        if pkg.version != "latest" {
            header.push(Span::styled(
                format!("  {}", pkg.version),
                Style::default().fg(Color::DarkGray),
            ));
        }
        let mut lines: Vec<Line> = vec![Line::from(header), Line::from("")];

        let desc = pkg.description.as_deref().unwrap_or("No description available.");
        lines.push(Line::from(Span::styled(
            format!(" {}", desc),
            Style::default().fg(Color::Gray),
        )));
        lines.push(Line::from(""));

        if pkg.installed {
            lines.push(Line::from(Span::styled(
                " ✓ installed",
                Style::default().fg(Color::Green),
            )));
        }
        if pkg.extra.out_of_date.is_some() {
            lines.push(Line::from(Span::styled(
                " ! flagged out of date",
                Style::default().fg(Color::Yellow),
            )));
        }
        if let Some(votes) = pkg.extra.aur_votes {
            lines.push(detail_row("votes", &fmt_count(votes as f64)));
        }
        if pkg.popularity > 0.0 {
            lines.push(detail_row("score", &fmt_count(pkg.popularity)));
        }
        if let Some(m) = &pkg.maintainer {
            lines.push(detail_row("by", m));
        }
        if !pkg.extra.license.is_empty() {
            lines.push(detail_row("license", &pkg.extra.license.join(", ")));
        }
        if !pkg.extra.keywords.is_empty() {
            let kw: Vec<_> = pkg.extra.keywords.iter().take(6).cloned().collect();
            lines.push(detail_row("tags", &kw.join(", ")));
        }
        if let Some(url) = &pkg.url {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                url.clone(),
                Style::default().fg(Color::Blue),
            )));
        }

        let details = Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: true });
        f.render_widget(details, area);
    }

    fn render_footer(&self, f: &mut Frame, area: ratatui::layout::Rect) {
        let selected = if self.selected.is_empty() {
            String::new()
        } else {
            format!("{} selected · ", self.selected.len())
        };
        let help = Paragraph::new(format!(
            " {selected}space select · ctrl+a all · ctrl+w clear word · enter install · esc quit"
        ))
        .style(Style::default().fg(Color::DarkGray));
        f.render_widget(help, area);
    }
}

/// One dim horizontal rule.
fn render_separator(f: &mut Frame, area: ratatui::layout::Rect) {
    let rule = "─".repeat(area.width as usize);
    f.render_widget(
        Paragraph::new(rule).style(Style::default().fg(Color::Rgb(60, 60, 70))),
        area,
    );
}

/// Split `name` into spans, bolding+coloring the slice that matches `query`
/// (case-insensitive) so users can see *why* a result matched as they type.
fn highlight_match(name: &str, query: &str, cursor: bool) -> Vec<Span<'static>> {
    let base = Style::default()
        .fg(if cursor { Color::White } else { Color::Cyan })
        .add_modifier(Modifier::BOLD);
    let plain = vec![Span::styled(name.to_string(), base)];

    let q = query.trim().to_lowercase();
    // Byte-index slicing below is only safe for ASCII names; bail otherwise.
    if q.is_empty() || !name.is_ascii() {
        return plain;
    }

    match name.to_lowercase().find(&q) {
        Some(pos) => {
            let end = pos + q.len();
            vec![
                Span::styled(name[..pos].to_string(), base),
                Span::styled(
                    name[pos..end].to_string(),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(name[end..].to_string(), base),
            ]
        }
        None => plain,
    }
}

fn detail_row<'a>(label: &'a str, value: &str) -> Line<'a> {
    Line::from(vec![
        Span::styled(format!(" {label} "), Style::default().fg(Color::DarkGray)),
        Span::styled(value.to_string(), Style::default().fg(Color::White)),
    ])
}

pub enum SearchAction {
    Quit,
    Install(Vec<Package>),
}

// Console output helpers
pub fn print_package_details(pkg: &Package) {
    println!();
    println!("Package: {}", pkg.name.cyan().bold());
    println!("Version: {}", pkg.version.green());

    if let Some(desc) = &pkg.description {
        println!("Description: {}", desc);
    }

    if let Some(url) = &pkg.url {
        println!("URL: {}", url.blue());
    }

    if let Some(maintainer) = &pkg.maintainer {
        println!("Maintainer: {}", maintainer);
    }

    if let Some(votes) = pkg.extra.aur_votes {
        println!("Votes: {}", votes.to_string().yellow());
    }

    if pkg.popularity > 0.0 {
        println!("Popularity: {:.2}", pkg.popularity);
    }

    if !pkg.extra.depends.is_empty() {
        println!(
            "Dependencies: {}",
            pkg.extra.depends.join(", ").bright_black()
        );
    }

    if pkg.extra.out_of_date.is_some() {
        println!(
            "{}",
            "WARNING: This package is flagged as out of date!"
                .red()
                .bold()
        );
    }

    if pkg.installed {
        println!("Status: {}", "Installed".green().bold());
    }

    if !pkg.extra.license.is_empty() {
        println!("License: {}", pkg.extra.license.join(", "));
    }

    println!();
}

pub fn print_search_results(packages: &[Package], pm_name: &str) {
    println!();
    for pkg in packages {
        let mut markers = String::new();
        if let Some(votes) = pkg.extra.aur_votes {
            markers.push_str(&format!("  ▲{}", votes).bright_black().to_string());
        }
        if pkg.installed {
            markers.push_str(&format!("  {}", "✓".green()));
        }
        if pkg.extra.out_of_date.is_some() {
            markers.push_str(&format!("  {}", "!".yellow()));
        }

        println!(
            "{} {}{}",
            pkg.name.cyan().bold(),
            pkg.version.bright_black(),
            markers
        );

        if let Some(first_line) = pkg.description.as_deref().and_then(|d| d.lines().next()) {
            println!("  {}", truncate_str(first_line, 76).bright_black());
        }
    }
    println!();
    println!(
        "{} results {}",
        packages.len().to_string().bold(),
        format!("· {}", pm_name).bright_black()
    );
}

pub fn print_install_summary(results: &[InstallResult]) {
    if results.is_empty() {
        return;
    }

    println!();
    let mut ok = 0;
    for result in results {
        if result.success {
            println!(" {} {}", "✓".green().bold(), result.package);
            ok += 1;
        } else {
            println!(
                " {} {} {}",
                "✗".red().bold(),
                result.package,
                format!("— {}", result.message.as_deref().unwrap_or("failed")).bright_black()
            );
        }
    }

    let failed = results.len() - ok;
    if failed > 0 {
        println!(
            " {} installed · {} failed",
            ok.to_string().green().bold(),
            failed.to_string().red().bold()
        );
    }
}

pub fn print_error(msg: &str) {
    eprintln!("{} {}", "[ERROR]".red().bold(), msg);
}

pub fn print_success(msg: &str) {
    println!("{} {}", "[OK]".green(), msg);
}

pub fn print_info(msg: &str) {
    println!("{} {}", "-->".blue(), msg);
}

pub fn print_warning(msg: &str) {
    println!("{} {}", "[WARN]".yellow(), msg);
}
