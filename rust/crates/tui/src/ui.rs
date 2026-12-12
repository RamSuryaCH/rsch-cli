use crate::app::{App, Kind};
use ratatui::layout::Rect;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use rsch_core::Mode;

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(3),
    ])
    .split(area);

    let mode_color = match app.mode {
        Mode::ReadOnly => Color::Green,
        Mode::Ask => Color::Cyan,
        Mode::WorkspaceWrite => Color::Yellow,
        Mode::Full => Color::Red,
    };
    let header = Line::from(vec![
        Span::styled(
            " rsch ",
            Style::new()
                .bg(Color::Cyan)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" {} ", app.provider)),
        Span::styled(
            format!(" {} ", app.mode.as_str()),
            Style::new().fg(mode_color).add_modifier(Modifier::BOLD),
        ),
    ]);
    f.render_widget(Paragraph::new(header), chunks[0]);

    // Transcript: wrap ourselves so scrolling by line count is exact.
    let width = chunks[1].width.saturating_sub(2).max(10) as usize;
    let mut lines: Vec<Line> = vec![];
    for e in &app.entries {
        let (prefix, style) = match e.kind {
            Kind::Banner => (
                "",
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Kind::User => (
                "› ",
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Kind::Assistant => ("", Style::new()),
            Kind::ToolCall => ("⚙ ", Style::new().fg(Color::Yellow)),
            Kind::ToolOk => ("  ✓ ", Style::new().fg(Color::DarkGray)),
            Kind::ToolErr => ("  ✗ ", Style::new().fg(Color::Red)),
            Kind::Notice => ("• ", Style::new().fg(Color::Magenta)),
            Kind::Error => (
                "! ",
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
        };
        let indent = " ".repeat(prefix.chars().count());
        let mut first = true;
        for raw in e.text.lines() {
            for w in textwrap::wrap(raw, width.saturating_sub(prefix.chars().count()).max(8)) {
                let lead = if first {
                    prefix.to_string()
                } else {
                    indent.clone()
                };
                first = false;
                lines.push(Line::from(Span::styled(format!("{lead}{w}"), style)));
            }
        }
        lines.push(Line::raw(""));
    }
    let h = chunks[1].height.saturating_sub(0) as usize;
    let max_scroll = lines.len().saturating_sub(h);
    let scroll = app.scroll.min(max_scroll);
    let end = lines.len() - scroll;
    let start = end.saturating_sub(h);
    f.render_widget(Paragraph::new(lines[start..end].to_vec()), chunks[1]);

    let status = if app.busy {
        format!(
            " {} working…  Ctrl+C to interrupt",
            SPINNER[app.tick % SPINNER.len()]
        )
    } else if scroll > 0 {
        format!(" scrolled up {scroll} lines (PgDn)")
    } else {
        format!(
            " {}  ·  ctx {} tok  ·  out {} tok",
            short(&app.workspace),
            app.last_prompt_tokens,
            app.total_completion_tokens
        )
    };
    f.render_widget(
        Paragraph::new(status).style(Style::new().fg(Color::DarkGray)),
        chunks[2],
    );

    let inner_w = chunks[3].width.saturating_sub(4) as usize;
    let chars: Vec<char> = app.input.chars().collect();
    let visible: String = chars[chars.len().saturating_sub(inner_w)..]
        .iter()
        .collect();
    let input = Paragraph::new(format!("› {visible}")).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(if app.busy {
                Color::DarkGray
            } else {
                Color::Cyan
            })),
    );
    f.render_widget(input, chunks[3]);
    let cx = chunks[3].x + 3 + chars.len().min(inner_w) as u16;
    f.set_cursor_position((cx, chunks[3].y + 1));

    if let Some(a) = &app.approval {
        draw_approval(f, area, a);
    }
}

fn draw_approval(f: &mut Frame, area: Rect, a: &crate::app::Approval) {
    let w = area.width.saturating_sub(6).clamp(20, 110);
    let max_h = area.height.saturating_sub(4).clamp(8, 30);
    let mut lines: Vec<Line> = vec![Line::from(vec![
        Span::styled(
            if a.rewind.is_some() {
                "Restore files from checkpoint"
            } else {
                "Run "
            },
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if a.rewind.is_some() {
                String::new()
            } else {
                a.name.clone()
            },
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        Span::raw("?"),
    ])];
    match &a.preview {
        Some(p) => {
            lines.push(Line::raw(""));
            let body_max = max_h.saturating_sub(6) as usize;
            let all: Vec<&str> = p.lines().collect();
            for l in all.iter().take(body_max) {
                let style = if l.starts_with("+++") || l.starts_with("---") {
                    Style::new().add_modifier(Modifier::BOLD)
                } else if l.starts_with('+') {
                    Style::new().fg(Color::Green)
                } else if l.starts_with('-') {
                    Style::new().fg(Color::Red)
                } else if l.starts_with("@@") {
                    Style::new().fg(Color::Cyan)
                } else {
                    Style::new()
                };
                lines.push(Line::from(Span::styled((*l).to_string(), style)));
            }
            if all.len() > body_max {
                lines.push(Line::styled(
                    format!("… {} more lines", all.len() - body_max),
                    Style::new().fg(Color::DarkGray),
                ));
            }
        }
        None => lines.push(Line::raw(a.args.clone())),
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" y ", Style::new().bg(Color::Green).fg(Color::Black)),
        Span::raw(" approve   "),
        Span::styled(" n ", Style::new().bg(Color::Red).fg(Color::Black)),
        Span::raw(" decline (or Esc)"),
    ]));
    let h = (lines.len() as u16 + 2).min(max_h).min(area.height);
    let r = Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w.min(area.width),
        height: h,
    };
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::new().fg(Color::Yellow))
                .title(" Approval needed "),
        ),
        r,
    );
}

fn short(p: &str) -> String {
    let n = p.chars().count();
    if n <= 40 {
        p.to_string()
    } else {
        format!("…{}", p.chars().skip(n - 39).collect::<String>())
    }
}
