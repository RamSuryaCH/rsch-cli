use crate::app::{App, Kind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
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
}

fn short(p: &str) -> String {
    let n = p.chars().count();
    if n <= 40 {
        p.to_string()
    } else {
        format!("…{}", p.chars().skip(n - 39).collect::<String>())
    }
}
