//! Per-view preview-pane builders. Each `preview_X` returns the
//! Vec<Line> for the right-hand pane when a row in view X is selected.
//! Heavier than the row formatters — they may shell out to `tmux` or
//! `git`, which is fine for one-selection-at-a-time but would be wrong
//! per-row (hence the format.rs / preview.rs split).

use ansi_to_tui::IntoText;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::snooze;
use crate::theme::Theme;
use crate::tmux;

use super::format::{cwd_for_display, truncate};
use super::AppData;

/// Fewest pane lines a preview shows, even when the header and footer
/// already fill the preview area (the preview scrolls then).
const MIN_PANE_PREVIEW_LINES: usize = 3;

/// Inner size of the preview area, in cells. The live pane capture
/// fills whatever rows the header and footer leave, and each captured
/// line is cut to `cols` so a pane wider than the preview does not wrap
/// into broken half-lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PreviewSize {
    pub(crate) rows: usize,
    pub(crate) cols: usize,
}

pub(super) fn preview_session(
    data: &AppData,
    name: &str,
    theme: &Theme,
    size: PreviewSize,
) -> Vec<Line<'static>> {
    // Per-pane breakdown so the preview shows what's actually running where,
    // not just a window count. We cross-reference data.agents so panes
    // hosting a claude process get a marker — the Sessions view now hints
    // at the Agents view rather than feeling disconnected from it.
    let target = tmux::exact_target(name);
    // `-s` scopes to every pane in the targeted session. The previous
    // `-a` listed every pane on the SERVER (ignoring -t), so with 2+
    // sessions the breakdown showed other sessions' windows too.
    let panes_raw = tmux::run([
        "list-panes",
        "-s",
        "-t",
        &target,
        "-F",
        // session\twindow_idx\twindow_name\tpane_idx\tpane_current_command\tpane_current_path
        "#{session_name}\t#{window_index}\t#{window_name}\t#{pane_index}\t#{pane_current_command}\t#{pane_current_path}",
    ])
    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    .unwrap_or_default();
    let meta = tmux::run([
        "display-message",
        "-p",
        "-t",
        &target,
        "created: #{t:session_created}\nactivity: #{t:session_activity}",
    ])
    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    .unwrap_or_default();
    let attached = tmux::run([
        "display-message",
        "-p",
        "-t",
        &target,
        "#{session_attached}",
    ])
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    .unwrap_or_default();

    let mut lines = vec![Line::from(vec![
        Span::styled("session: ", Style::default().fg(theme.muted)),
        Span::styled(
            name.to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
    ])];

    if attached != "0" && !attached.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  attached by {} client(s)", attached),
            Style::default().fg(theme.success),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "  detached".to_string(),
            Style::default().fg(theme.muted),
        )));
    }
    lines.push(Line::from(""));

    // Group panes by window for a sensible visual layout.
    let mut by_window: std::collections::BTreeMap<String, Vec<(String, String, String, String)>> =
        std::collections::BTreeMap::new();
    for line in panes_raw.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() != 6 {
            continue;
        }
        let window_key = format!("{:>3}: {}", parts[1], parts[2]);
        by_window.entry(window_key).or_default().push((
            parts[3].to_string(),
            parts[4].to_string(),
            parts[5].to_string(),
            format!("{}:{}.{}", parts[0], parts[1], parts[3]),
        ));
    }

    if by_window.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no panes — session probably just died)".to_string(),
            Style::default().fg(theme.muted),
        )));
    }

    for (window_label, panes) in by_window {
        lines.push(Line::from(Span::styled(
            format!(
                "  {} ({} pane{})",
                window_label,
                panes.len(),
                if panes.len() == 1 { "" } else { "s" }
            ),
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        )));
        for (pane_idx, cmd, cwd, target) in panes {
            let is_agent = data.agents.iter().any(|a| a.target == target);
            // Lozenge marks claude-hosting panes so the Sessions view
            // surfaces what the Agents view tracks, without an emoji.
            let marker = if is_agent { "◆ " } else { "  " };
            let marker_style = if is_agent {
                Style::default().fg(theme.success)
            } else {
                Style::default().fg(theme.muted)
            };
            let cwd_short = cwd_for_display(std::path::Path::new(&cwd));
            lines.push(Line::from(vec![
                Span::styled(
                    format!("    {}.", pane_idx),
                    Style::default().fg(theme.muted),
                ),
                Span::raw(" "),
                Span::styled(marker.to_string(), marker_style),
                Span::styled(
                    format!("{:<14}", truncate(&cmd, 14)),
                    Style::default().fg(theme.fg),
                ),
                Span::raw(" "),
                Span::styled(cwd_short, Style::default().fg(theme.muted)),
            ]));
        }
    }

    // Live look at the session's active pane so the user sees what's
    // on screen before attaching. capture-pane with a session target
    // captures that session's active pane.
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "── active pane ───────────────".to_string(),
        Style::default().fg(theme.border),
    )));
    // Footer below the capture: one blank line, then the meta lines.
    let footer_rows = 1 + meta.lines().count();
    let rows = pane_rows(size.rows, lines.len(), footer_rows);
    match capture_pane(&target) {
        Some(text) => push_capture(&mut lines, &text, rows, size.cols, theme),
        None => lines.push(Line::from(Span::styled(
            "no capture — pane gone?".to_string(),
            Style::default().fg(theme.muted),
        ))),
    }

    lines.push(Line::from(""));
    for l in meta.lines() {
        lines.push(Line::from(Span::styled(
            l.to_string(),
            Style::default().fg(theme.muted),
        )));
    }
    lines
}

pub(super) fn preview_agent(
    data: &AppData,
    target: &str,
    theme: &Theme,
    size: PreviewSize,
) -> Vec<Line<'static>> {
    let Some(agent) = data.agents.iter().find(|a| a.target == target) else {
        return vec![Line::from(Span::styled(
            "agent gone — refresh",
            Style::default().fg(theme.muted),
        ))];
    };
    let (marker_text, marker_style, status_text, status_style) =
        super::format::agent_status(data, agent, theme);

    // Compact header: who, then status · cwd · [snoozed].
    let mut status_spans = vec![
        Span::styled(marker_text, marker_style),
        Span::styled(status_text, status_style),
        Span::styled(
            format!(" · {}", cwd_for_display(&agent.cwd)),
            Style::default().fg(theme.muted),
        ),
    ];
    if let Some(until) = data.snoozes.snoozes.get(target) {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if *until > now_secs {
            status_spans.push(Span::styled(
                format!(
                    " · snoozed {}",
                    snooze::format_duration(std::time::Duration::from_secs(*until - now_secs))
                ),
                Style::default().fg(theme.warning),
            ));
        }
    }
    let mut lines = vec![
        Line::from(vec![
            Span::styled("agent: ", Style::default().fg(theme.muted)),
            Span::styled(
                target.to_string(),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(status_spans),
        Line::from(""),
    ];

    // Body: a live look at the agent's OWN pane. transcript_path is
    // discovered per-CWD (agents::scan calls provider.latest_transcript
    // per cwd), so agents sharing a cwd — the common case for two
    // panes in one tmux session — resolved to the same newest
    // transcript file and previewed identically. The pane is the only
    // source that's always unique per agent, since agent.target
    // (`session:window.pane`) is unique by construction. Falls back to
    // the metadata card so the pane is never bare when capture fails
    // (e.g. the pane vanished between scan and render).
    match capture_pane(&agent.target) {
        Some(text) => {
            lines.push(Line::from(Span::styled(
                "── pane ──────────────────────".to_string(),
                Style::default().fg(theme.border),
            )));
            // Footer below the capture: blank line + key hints.
            let rows = pane_rows(size.rows, lines.len(), 2);
            push_capture(&mut lines, &text, rows, size.cols, theme);
        }
        None => push_metadata_card(&mut lines, agent, "no capture — pane gone?", theme),
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↵ jump to pane   s snooze   S clear snooze".to_string(),
        Style::default().fg(theme.muted),
    )));
    lines
}

/// The visible screen of `target`'s pane, with its colours (`-e`).
fn capture_pane(target: &str) -> Option<String> {
    tmux::run(["capture-pane", "-p", "-e", "-t", target])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Rows left for the pane capture once `used` header rows and
/// `footer` rows are placed in a preview `total` rows tall.
fn pane_rows(total: usize, used: usize, footer: usize) -> usize {
    total
        .saturating_sub(used + footer)
        .max(MIN_PANE_PREVIEW_LINES)
}

/// Append the last `rows` non-blank-trailing lines of a `capture-pane
/// -e` dump to `lines`, keeping the pane's colours and cutting each line
/// to `cols` cells. Text the pane leaves uncoloured gets `theme.fg`.
fn push_capture(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    rows: usize,
    cols: usize,
    theme: &Theme,
) {
    let shown = capture_lines(text, rows, cols);
    if shown.is_empty() {
        lines.push(Line::from(Span::styled(
            "(pane is blank)".to_string(),
            Style::default().fg(theme.muted),
        )));
        return;
    }
    let base = Style::default().fg(theme.fg);
    lines.extend(shown.into_iter().map(|l| l.style(base)));
}

/// Parse a `capture-pane -e` dump into styled lines: the trailing
/// window of at most `rows` lines (see `tail_window`), each made safe
/// for ratatui and cut to `cols` cells. Pure so it's testable without a
/// real tmux pane.
fn capture_lines(text: &str, rows: usize, cols: usize) -> Vec<Line<'static>> {
    let parsed = text
        .as_bytes()
        .into_text()
        .unwrap_or_else(|_| ratatui::text::Text::raw(text.to_string()));
    let all: Vec<Line<'static>> = parsed
        .lines
        .into_iter()
        .map(|l| fit_width(clean_capture_line(l), cols))
        .collect();
    tail_window(&all, rows).to_vec()
}

/// Make one captured line safe for ratatui. capture-pane returns the
/// pane's cells verbatim: real tabs survive (ratatui renders them as
/// garbage — expand to spaces) and other control chars (\r, \x08,
/// \x07, …) are dropped.
fn clean_capture_line(line: Line<'static>) -> Line<'static> {
    let spans = line
        .spans
        .into_iter()
        .map(|s| {
            let content: String = s
                .content
                .replace('\t', "    ")
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            Span::styled(content, s.style)
        })
        .collect::<Vec<_>>();
    Line::from(spans).style(line.style)
}

/// Cut `line` to at most `cols` display cells, keeping span styles.
/// A pane wider than the preview would otherwise wrap every long line
/// (full-width rules especially) into a full row plus a stray stub.
fn fit_width(line: Line<'static>, cols: usize) -> Line<'static> {
    let mut left = cols;
    let mut spans = Vec::with_capacity(line.spans.len());
    for s in line.spans {
        if left == 0 {
            break;
        }
        let mut content = String::new();
        for c in s.content.chars() {
            let w = c.width().unwrap_or(0);
            if w > left {
                left = 0;
                break;
            }
            left -= w;
            content.push(c);
        }
        spans.push(Span::styled(content, s.style));
    }
    Line::from(spans).style(line.style)
}

/// Trailing window of a capture: trims trailing blank lines first (a
/// mostly-empty pane would otherwise preview as `max` blank rows), then
/// keeps at most `max` of what's left.
fn tail_window<'a>(all: &'a [Line<'static>], max: usize) -> &'a [Line<'static>] {
    let end = all
        .iter()
        .rposition(|l| l.spans.iter().any(|s| !s.content.trim().is_empty()))
        .map(|i| i + 1)
        .unwrap_or(0);
    &all[end.saturating_sub(max)..end]
}

/// Metadata card shown in place of a live pane capture — when the
/// pane vanished (target gone) there's nothing else to show. Pure
/// (no tmux) so it's directly testable.
fn push_metadata_card(
    lines: &mut Vec<Line<'static>>,
    agent: &crate::agents::Agent,
    why: &str,
    theme: &Theme,
) {
    lines.push(Line::from(Span::styled(
        why.to_string(),
        Style::default().fg(theme.muted),
    )));
    lines.push(Line::from(""));
    let kv = |k: &str, v: String| -> Line<'static> {
        Line::from(vec![
            Span::styled(format!("{:<10}", k), Style::default().fg(theme.muted)),
            Span::styled(v, Style::default().fg(theme.fg)),
        ])
    };
    lines.push(kv("session", agent.session.clone()));
    lines.push(kv(
        "window",
        format!("{} ({})", agent.window_name, agent.window_index),
    ));
    lines.push(kv("pane", agent.pane_index.clone()));
    lines.push(kv("pid", agent.agent_pid.to_string()));
    lines.push(kv(
        "provider",
        crate::provider::by_id(agent.provider_id)
            .map(|p| p.label().to_string())
            .unwrap_or_else(|| agent.provider_id.to_string()),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::testutil::{mk_agent, mk_data};

    fn theme() -> crate::theme::Theme {
        crate::theme::load()
    }

    fn lines_text(lines: &[ratatui::text::Line<'static>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn agent_preview_gone_agent_degrades() {
        // Early-return path — no agent found, so preview_agent never
        // reaches the pane-capture code and stays tmux-free.
        let data = mk_data(vec![], vec![]);
        let text = lines_text(&preview_agent(
            &data,
            "nope:0.0",
            &theme(),
            PreviewSize::default(),
        ));
        assert!(text.contains("gone"));
    }

    // preview_agent's live-pane body (like preview_session's) shells out
    // to tmux and can't be exercised in a hermetic test. Its two extracted
    // pure pieces — capture parsing (tail window, width cut, colours),
    // the row budget and the metadata fallback card — are tested
    // directly below instead.

    fn captured(text: &str, rows: usize, cols: usize) -> String {
        lines_text(&capture_lines(text, rows, cols))
    }

    #[test]
    fn capture_trims_trailing_blanks_before_capping() {
        // Trailing blanks are dropped first, then capped to `rows` — a
        // mostly-empty pane must not preview as rows of blank lines.
        assert_eq!(captured("one\ntwo\nthree\n\n\n", 2, 80), "two\nthree");
    }

    #[test]
    fn capture_keeps_everything_under_the_cap() {
        assert_eq!(captured("only one line\n", 12, 80), "only one line");
    }

    #[test]
    fn capture_all_blank_is_empty() {
        assert!(capture_lines("\n  \n\n", 12, 80).is_empty());
    }

    /// A line holding only escape sequences is blank on screen.
    #[test]
    fn capture_treats_escape_only_lines_as_blank() {
        assert_eq!(captured("x\n\x1b[0m\n\x1b[31m  \x1b[0m\n", 12, 80), "x");
    }

    #[test]
    fn capture_keeps_pane_colours() {
        let lines = capture_lines("\x1b[31mred\x1b[0m plain\n", 12, 80);
        let red = lines[0]
            .spans
            .iter()
            .find(|s| s.content == "red")
            .expect("red span");
        assert_eq!(red.style.fg, Some(ratatui::style::Color::Red));
    }

    /// A pane wider than the preview is cut, not wrapped: wrapping
    /// turns each full-width rule into a full row plus a stray stub.
    #[test]
    fn capture_cuts_lines_to_preview_width() {
        assert_eq!(captured("abcdef\n", 12, 3), "abc");
        assert_eq!(captured("\x1b[31mab\x1b[32mcd\x1b[0m\n", 12, 3), "abc");
    }

    /// Width is counted in cells: a wide char that would straddle the
    /// edge is dropped rather than overflowing it.
    #[test]
    fn capture_cut_counts_wide_chars_as_two_cells() {
        assert_eq!(captured("ắđ漢字\n", 12, 3), "ắđ");
        assert_eq!(captured("ắđ漢字\n", 12, 4), "ắđ漢");
    }

    #[test]
    fn pane_rows_fill_what_header_and_footer_leave() {
        assert_eq!(pane_rows(40, 10, 3), 27);
    }

    #[test]
    fn pane_rows_never_drop_below_the_floor() {
        assert_eq!(pane_rows(10, 10, 3), MIN_PANE_PREVIEW_LINES);
        assert_eq!(pane_rows(0, 0, 0), MIN_PANE_PREVIEW_LINES);
    }

    #[test]
    fn metadata_card_shows_agent_facts_and_reason() {
        let a = mk_agent("work:1.0", "work", 100);
        let mut lines = vec![];
        push_metadata_card(&mut lines, &a, "no capture — pane gone?", &theme());
        let text = lines_text(&lines);
        assert!(text.contains("no capture"));
        assert!(text.contains("session"));
        assert!(text.contains("pid"));
        assert!(text.contains("provider"));
    }

    /// Real tabs survive capture-pane (tmux returns the pane's cells
    /// verbatim) and ratatui renders them as garbage — they must be
    /// expanded to spaces, not kept.
    #[test]
    fn capture_line_expands_tabs_to_spaces() {
        assert_eq!(captured("a\tb\n", 12, 80), "a    b");
    }

    #[test]
    fn capture_line_strips_other_control_chars() {
        assert_eq!(captured("a\rb\x08c\x07d\n", 12, 80), "abcd");
    }

    #[test]
    fn capture_line_passes_plain_text_through() {
        assert_eq!(captured("plain · text\n", 12, 80), "plain · text");
    }
}
