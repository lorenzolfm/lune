use std::cmp::Ordering;
use std::num::NonZeroUsize;

pub const SCREEN_LINES_MAX: usize = 40;

pub const CHOICES_MAX: usize = 16;

const CLAUDE_CURSOR: &str = "❯ ";

const CODEX_CURSOR: &str = "› ";

const PI_CURSORS: [&str; 4] = ["→ ", CLAUDE_CURSOR, CODEX_CURSOR, "> "];

const AGY_CURSORS: [&str; 4] = ["● ", CLAUDE_CURSOR, CODEX_CURSOR, "> "];

const CURSOR_WIDTH: usize = 2;

const CLAUDE_INPUT: char = '❯';

const RULE: char = '─';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptStyle {
    Claude,
    Codex,
    Pi,
    Antigravity,
}

impl PromptStyle {
    const fn cursors(self) -> &'static [&'static str] {
        match self {
            PromptStyle::Claude => &[CLAUDE_CURSOR],
            PromptStyle::Codex => &[CODEX_CURSOR],
            PromptStyle::Pi => &PI_CURSORS,
            PromptStyle::Antigravity => &AGY_CURSORS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    labels: Vec<String>,
    at: usize,
    asked: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moves {
    Up(usize),
    Down(usize),
    Stay,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Words,
    Menu(Choices),
    TooMany(usize),
    Alone(String),
}

enum Row<'l> {
    Choice(&'l str),
    Under,
    Apart,
}

impl Seen {
    #[must_use]
    pub fn of(screen: &str) -> Seen {
        Seen::of_style(screen, PromptStyle::Claude)
    }

    #[must_use]
    pub fn of_style(screen: &str, style: PromptStyle) -> Seen {
        let lines: Vec<&str> = screen.lines().collect();
        let tail = &lines[lines.len().saturating_sub(SCREEN_LINES_MAX)..];
        assert!(
            tail.len() <= SCREEN_LINES_MAX,
            "{} lines looked at",
            tail.len()
        );
        let live = match style {
            PromptStyle::Claude => past_input(tail),
            PromptStyle::Codex | PromptStyle::Pi | PromptStyle::Antigravity => 0,
        };
        assert!(
            live <= tail.len(),
            "the lines past the input are of the screen"
        );
        for (at, line) in tail.iter().enumerate().skip(live).rev() {
            if let Some((indent, chosen)) = style
                .cursors()
                .iter()
                .find_map(|cursor| cursor_on(line, cursor))
                && let Some(seen) = menu_at(tail, at, indent, chosen, style)
            {
                return seen;
            }
        }
        Seen::Words
    }
}

impl Choices {
    #[must_use]
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    #[must_use]
    pub fn at(&self) -> usize {
        self.at
    }

    #[must_use]
    pub fn asks_as(&self, other: &Choices) -> bool {
        let lines = self.asked.len().min(other.asked.len());
        let (mine, theirs) = (self.asked.len() - lines, other.asked.len() - lines);
        self.labels == other.labels && self.asked[mine..] == other.asked[theirs..]
    }

    pub fn moves_to(&self, index: usize, label: &str) -> Result<Moves, String> {
        assert!(
            self.at < self.labels.len(),
            "the cursor is on one of the choices"
        );
        assert!(
            self.labels.len() <= CHOICES_MAX,
            "{} choices",
            self.labels.len()
        );
        let Some(found) = self.labels.get(index) else {
            let shown = self.labels.len();
            return Err(format!(
                "choice {} is asked for, and the screen shows {shown}",
                index + 1
            ));
        };
        if found != label {
            return Err(format!(
                "choice {} is now {found:?}, not {label:?}",
                index + 1
            ));
        }
        let moves = match index.cmp(&self.at) {
            Ordering::Less => Moves::Up(self.at - index),
            Ordering::Greater => Moves::Down(index - self.at),
            Ordering::Equal => Moves::Stay,
        };
        if let Moves::Up(steps) | Moves::Down(steps) = moves {
            assert!(
                steps < self.labels.len(),
                "{steps} moves among {}",
                self.labels.len()
            );
        }
        Ok(moves)
    }
}

fn scan_siblings<'a>(
    lines: impl Iterator<Item = &'a str>,
    sibling: usize,
    mut accept: impl FnMut(&'a str) -> Option<&'a str>,
) -> (Vec<&'a str>, usize) {
    let mut found = Vec::new();
    let mut span = 0;
    for (offset, line) in lines.enumerate() {
        match row(line, sibling) {
            Row::Choice(text) => {
                let Some(label) = accept(text) else {
                    break;
                };
                found.push(label);
                span = offset + 1;
            }
            Row::Under => {}
            Row::Apart => break,
        }
    }
    (found, span)
}

fn menu_at(
    tail: &[&str],
    at: usize,
    indent: usize,
    chosen: &str,
    style: PromptStyle,
) -> Option<Seen> {
    assert!(at < tail.len(), "the cursor is on a line of the screen");
    let sibling = indent + CURSOR_WIDTH;
    let (above, first, chosen_label, below) = match style {
        PromptStyle::Claude => {
            let (above, span) = scan_siblings(tail[..at].iter().copied().rev(), sibling, Some);
            let (below, _) = scan_siblings(tail[at + 1..].iter().copied(), sibling, Some);
            (above, at - span, chosen, below)
        }
        PromptStyle::Codex => {
            let (chosen_number, chosen_label) = numbered_choice(chosen)?;
            let mut expected_above = NonZeroUsize::new(chosen_number.get() - 1);
            let (above, span) = scan_siblings(tail[..at].iter().copied().rev(), sibling, |text| {
                let expected = expected_above?;
                let (number, label) = numbered_choice(text)?;
                (number == expected).then(|| {
                    expected_above = NonZeroUsize::new(expected.get() - 1);
                    label
                })
            });
            if expected_above.is_some() {
                return None;
            }
            let mut expected_below = chosen_number.checked_add(1);
            let (below, _) = scan_siblings(tail[at + 1..].iter().copied(), sibling, |text| {
                let expected = expected_below?;
                let (number, label) = numbered_choice(text)?;
                (number == expected).then(|| {
                    expected_below = expected.checked_add(1);
                    label
                })
            });
            (above, at - span, chosen_label, below)
        }
        PromptStyle::Pi | PromptStyle::Antigravity => {
            if let Some((chosen_number, chosen_label)) = numbered_choice(chosen) {
                let mut expected_above = NonZeroUsize::new(chosen_number.get() - 1);
                let (above, span) =
                    scan_siblings(tail[..at].iter().copied().rev(), sibling, |text| {
                        let expected = expected_above?;
                        let (number, label) = numbered_choice(text)?;
                        (number == expected).then(|| {
                            expected_above = NonZeroUsize::new(expected.get() - 1);
                            label
                        })
                    });
                if expected_above.is_some() {
                    return None;
                }
                let mut expected_below = chosen_number.checked_add(1);
                let (below, _) = scan_siblings(tail[at + 1..].iter().copied(), sibling, |text| {
                    let expected = expected_below?;
                    let (number, label) = numbered_choice(text)?;
                    (number == expected).then(|| {
                        expected_below = expected.checked_add(1);
                        label
                    })
                });
                (above, at - span, chosen_label, below)
            } else {
                let (above, span) = scan_siblings(tail[..at].iter().copied().rev(), sibling, Some);
                let (below, _) = scan_siblings(tail[at + 1..].iter().copied(), sibling, Some);
                (above, at - span, chosen, below)
            }
        }
    };
    if above.is_empty() && below.is_empty() {
        return match style {
            PromptStyle::Claude => Some(Seen::Alone(chosen.to_owned())),
            PromptStyle::Codex | PromptStyle::Pi | PromptStyle::Antigravity => None,
        };
    }
    let shown = above
        .iter()
        .rev()
        .chain([&chosen_label])
        .chain(below.iter());
    let labels: Vec<String> = shown
        .enumerate()
        .map(|(index, label)| match style {
            PromptStyle::Claude | PromptStyle::Pi | PromptStyle::Antigravity => {
                unnumbered(index, label)
            }
            PromptStyle::Codex => (*label).to_owned(),
        })
        .collect();
    assert_eq!(labels.len(), above.len() + 1 + below.len());
    if labels.len() > CHOICES_MAX {
        return Some(Seen::TooMany(labels.len()));
    }
    let asked = tail[..first]
        .iter()
        .map(|line| (*line).to_owned())
        .collect();
    let choices = Choices {
        labels,
        at: above.len(),
        asked,
    };
    assert!(
        choices.labels.len() >= 2,
        "a menu offers a choice besides the cursor's"
    );
    assert!(
        choices.at < choices.labels.len(),
        "the cursor is on one of the choices"
    );
    Some(Seen::Menu(choices))
}

fn numbered_choice(text: &str) -> Option<(NonZeroUsize, &str)> {
    let (digits, rest) = text.split_once(". ")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: NonZeroUsize = digits.parse().ok()?;
    let label = rest.trim();
    (!label.is_empty()).then_some((number, label))
}

fn past_input(lines: &[&str]) -> usize {
    let input = (1..lines.len())
        .rev()
        .find(|&at| is_rule(lines[at - 1]) && is_input(lines[at]));
    let Some(input) = input else {
        return 0;
    };
    let closed = (input + 1..lines.len()).find(|&at| is_rule(lines[at]));
    closed.map_or(input + 1, |rule| rule + 1)
}

fn is_rule(line: &str) -> bool {
    let line = line.trim_end();
    !line.is_empty() && line.chars().all(|c| c == RULE)
}

fn is_input(line: &str) -> bool {
    line.strip_prefix(CLAUDE_INPUT)
        .is_some_and(|rest| !rest.starts_with(' '))
}

fn cursor_on<'a>(line: &'a str, cursor: &str) -> Option<(usize, &'a str)> {
    let shown = line.trim_start_matches(' ');
    let chosen = shown.strip_prefix(cursor)?.trim();
    (!chosen.is_empty()).then_some((line.len() - shown.len(), chosen))
}

fn row(line: &str, sibling: usize) -> Row<'_> {
    let shown = line.trim_start_matches(' ');
    let text = shown.trim_end();
    let indent = line.len() - shown.len();
    if text.is_empty() || indent < sibling {
        Row::Apart
    } else if indent == sibling {
        Row::Choice(text)
    } else {
        Row::Under
    }
}

fn unnumbered(index: usize, label: &str) -> String {
    let number = format!("{}. ", index + 1);
    label.strip_prefix(&number).unwrap_or(label).to_owned()
}

const TRUST_TEXT_LINES_MAX: usize = 256;

const _: () = assert!(TRUST_TEXT_LINES_MAX >= SCREEN_LINES_MAX);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustPrompt {
    FolderTrust,
    McpApproval,
}

impl TrustPrompt {
    #[must_use]
    pub fn describe(self, program: &str) -> String {
        assert!(!program.is_empty(), "program name is non-empty");
        match self {
            TrustPrompt::FolderTrust => format!("{program} stopped at a folder trust prompt"),
            TrustPrompt::McpApproval => {
                format!("{program} stopped at an MCP server approval prompt")
            }
        }
    }
}

#[must_use]
pub fn detect_trust_prompt(screen: &str) -> Option<TrustPrompt> {
    if let Seen::Menu(choices) = Seen::of_style(screen, PromptStyle::Claude)
        && let Some(found) = classify_claude_menu(&choices)
    {
        return Some(found);
    }
    if let Seen::Menu(choices) = Seen::of_style(screen, PromptStyle::Codex)
        && let Some(found) = classify_codex_menu(&choices)
    {
        return Some(found);
    }
    detect_tui_trust_dialog(screen)
}

#[must_use]
pub fn detect_trust_prompt_text(text: &str) -> Option<TrustPrompt> {
    if let Some(found) = detect_trust_prompt(text) {
        return Some(found);
    }
    for line in text.lines().take(TRUST_TEXT_LINES_MAX) {
        let Some(clean) = normalize_dialog_line(line) else {
            continue;
        };
        let lower = clean.to_ascii_lowercase();
        if is_folder_header(&lower)
            || lower == "yes, i trust this folder"
            || lower.contains("workspace is not trusted")
            || lower.contains("untrusted workspace")
            || lower.contains("folder is not trusted")
        {
            return Some(TrustPrompt::FolderTrust);
        }
        if lower.starts_with("new mcp server found in this project")
            || lower.contains("new mcp servers found in this project")
            || lower == "use this mcp server"
            || lower == "continue without using this mcp server"
        {
            return Some(TrustPrompt::McpApproval);
        }
    }
    None
}

fn classify_claude_menu(choices: &Choices) -> Option<TrustPrompt> {
    let asked_lower = choices.asked.join("\n").to_ascii_lowercase();
    let has_label = |needle: &str| {
        choices
            .labels
            .iter()
            .any(|label| label.to_ascii_lowercase().contains(needle))
    };
    if has_label("trust this folder")
        || (has_label("yes, proceed")
            && (asked_lower.contains("trust") || asked_lower.contains("safety check")))
    {
        return Some(TrustPrompt::FolderTrust);
    }
    if has_label("use this mcp server")
        || has_label("continue without using this mcp server")
        || (has_label("enable selected") && asked_lower.contains("mcp server"))
    {
        return Some(TrustPrompt::McpApproval);
    }
    None
}

fn classify_codex_menu(choices: &Choices) -> Option<TrustPrompt> {
    let asked_lower = choices.asked.join("\n").to_ascii_lowercase();
    let has_label = |needle: &str| {
        choices
            .labels
            .iter()
            .any(|label| label.to_ascii_lowercase().contains(needle))
    };
    let asks_trust = asked_lower.contains("trust")
        && (asked_lower.contains("folder")
            || asked_lower.contains("directory")
            || asked_lower.contains("workspace"));
    if has_label("trust this")
        || (asks_trust
            && (has_label("yes, continue") || has_label("yes, allow") || has_label("trust")))
    {
        return Some(TrustPrompt::FolderTrust);
    }
    None
}

fn is_folder_header(lower: &str) -> bool {
    lower == "trust this folder?"
        || lower.starts_with("trust this folder? codex can ")
        || lower.starts_with("do you trust the files in this folder")
        || lower.starts_with("quick safety check: is this a project you created or one you trust")
}

fn detect_tui_trust_dialog(screen: &str) -> Option<TrustPrompt> {
    let mut tail: Vec<&str> = screen.lines().rev().take(SCREEN_LINES_MAX).collect();
    tail.reverse();
    assert!(tail.len() <= SCREEN_LINES_MAX);
    let live = past_input(&tail);
    assert!(live <= tail.len());
    let mut has_folder_header = false;
    let mut has_folder_choice = false;
    let mut has_mcp_header = false;
    let mut has_mcp_choice = false;

    for line in &tail[live..] {
        let Some(clean) = normalize_dialog_line(line) else {
            continue;
        };
        let lower = clean.to_ascii_lowercase();
        if is_folder_header(&lower) {
            has_folder_header = true;
        }
        if lower == "yes, i trust this folder"
            || lower == "trust and continue"
            || lower == "no, exit"
            || lower == "don't trust"
            || lower == "do not trust"
            || lower == "trust folder"
        {
            has_folder_choice = true;
        }
        if lower.starts_with("new mcp server found in this project")
            || lower.contains("new mcp servers found in this project")
        {
            has_mcp_header = true;
        }
        if lower == "use this mcp server"
            || lower == "continue without using this mcp server"
            || lower == "enable selected"
        {
            has_mcp_choice = true;
        }
    }

    if has_folder_header && has_folder_choice {
        return Some(TrustPrompt::FolderTrust);
    }
    if has_mcp_header && has_mcp_choice {
        return Some(TrustPrompt::McpApproval);
    }
    None
}

fn normalize_dialog_line(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('+')
        || trimmed.starts_with('-')
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with('"')
        || trimmed.starts_with('\'')
    {
        return None;
    }
    let stripped = trimmed
        .trim_start_matches(['│', '┃', '║', ' ', '>', '❯', '▸', '›', '•', '●'])
        .trim_end_matches(['│', '┃', '║', ' ']);
    let stripped = if let Some((_, rest)) = numbered_choice(stripped) {
        rest
    } else {
        stripped
    };
    let stripped = stripped
        .strip_prefix("[✔]")
        .or_else(|| stripped.strip_prefix("[x]"))
        .or_else(|| stripped.strip_prefix("[ ]"))
        .map_or(stripped, str::trim);
    (!stripped.is_empty()).then_some(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERMISSION: &str = r#"
 ▐▛███▛█   Claude Code v2.1.330
▝▜██████▀  Opus 5.5 with high effort · Claude Ultra
 ▝▝   ▝▝   /tmp/claude-1000/permprobe/work


❯ Run exactly this bash command and nothing else: touch ./probe-file

● Bash(touch ./probe-file)
  ⎿  Waiting…

────────────────────────────────────────
 Bash command
 Tip: auto mode handles these prompts for you — choose "switch to auto mode" below
 Create empty probe file
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 touch ./probe-file
╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and always allow access to /tmp/claude-1000/permprobe/work from this project
   3. Yes, and switch to auto mode · auto mode handles these prompts for you
   4. No

 Esc to cancel · Tab to amend
"#;

    const TRUST: &str = r"
────────────────────────────────────────
 Accessing workspace:

 /tmp/claude-1000/permprobe/work

 Quick safety check: Is this a project you created or one you trust? (Like your own code, a
 well-known open source project, or work from your team). If not, take a moment to review what's in
 this folder first.

 Claude Code'll be able to read, edit, and execute files here.

 Security guide

   No, exit
 ❯ Yes, I trust this folder

 Enter to confirm · Esc to cancel
";

    const PROMPT: &str = r"
● I ran touch ./probe-file and nothing else.

✻ Sautéed for 8s · done 3:38 PM

────────────────────────────────────────
❯
────────────────────────────────────────
  Opus 5.5  ░░░░░░░░░░  4%  ctx
  ⏵⏵ auto mode on (shift+tab to cycle)
";

    fn labels(choices: &Choices) -> Vec<&str> {
        choices.labels().iter().map(String::as_str).collect()
    }

    fn menu(screen: &str) -> Choices {
        match Seen::of(screen) {
            Seen::Menu(choices) => choices,
            seen => panic!("{seen:?} is no menu"),
        }
    }

    #[test]
    fn a_permission_prompt_reads_as_its_numbered_choices() {
        let choices = menu(PERMISSION);
        let always =
            "Yes, and always allow access to /tmp/claude-1000/permprobe/work from this project";
        let auto = "Yes, and switch to auto mode · auto mode handles these prompts for you";
        assert_eq!(labels(&choices), ["Yes", always, auto, "No"]);
        assert_eq!(choices.at(), 0);
    }

    #[test]
    fn an_unnumbered_dialog_reads_with_its_cursor_where_it_is() {
        let choices = menu(TRUST);
        assert_eq!(labels(&choices), ["No, exit", "Yes, I trust this folder"]);
        assert_eq!(choices.at(), 1);
    }

    #[test]
    fn the_prompt_and_what_was_asked_above_it_are_no_choices() {
        assert_eq!(Seen::of(PROMPT), Seen::Words);
        let sent = "\n❯ please look at the failing test in the daemon\n  crate and tell me why it \
                    breaks when the socket\n  is gone\n\n● It is the socket path.\n";
        let rule = "─".repeat(40);
        let below = format!("{rule}\n  Opus 5.5  ░░░░░░░░░░  4%  ctx\n");
        assert_eq!(
            Seen::of(&format!("{sent}\n{rule}\n❯\u{a0}\n{below}")),
            Seen::Words
        );
        let draft = format!("{sent}\n{rule}\n❯\u{a0}and this\n  and that\n{below}");
        assert_eq!(Seen::of(&draft), Seen::Words);
    }

    #[test]
    fn a_cursor_with_no_choices_beside_it_and_no_input_below_is_alone() {
        let asked = "\n❯ Run exactly this bash command\n\n● Bash(touch ./probe-file)\n";
        assert_eq!(
            Seen::of(asked),
            Seen::Alone("Run exactly this bash command".to_owned())
        );
    }

    #[test]
    fn choices_read_past_the_lines_under_each_of_them() {
        let asked = "\n Which login should the app use?\n\n ❯ 1. OAuth\n      Sign in with Google\n   \
                     2. Password, kept by\n      the app itself\n      Email and password\n   3. \
                     Type something.\n\n Enter to select · Esc to cancel\n";
        let choices = menu(asked);
        assert_eq!(
            labels(&choices),
            ["OAuth", "Password, kept by", "Type something."]
        );
        assert_eq!(choices.at(), 0);
    }

    #[test]
    fn a_menu_asks_as_another_only_with_its_words_and_choices() {
        let on = |chosen: usize, asked: &str| {
            let rows = ["Yes", "No"].iter().enumerate().map(|(index, label)| {
                let cursor = if index == chosen { "❯ " } else { "  " };
                format!(" {cursor}{}. {label}\n", index + 1)
            });
            menu(&format!(
                "\n {asked}\n Do you want to proceed?\n{}",
                rows.collect::<String>()
            ))
        };
        let shown = on(1, "touch ./probe-file");
        assert!(
            on(0, "touch ./probe-file").asks_as(&shown),
            "the cursor moved alone"
        );
        assert!(
            !on(0, "rm -rf ./work").asks_as(&shown),
            "another command asks"
        );
        let fewer = menu(" Do you want to proceed?\n ❯ 1. Yes\n   2. Maybe\n");
        assert!(!fewer.asks_as(&shown), "other choices are offered");
    }

    #[test]
    fn a_menu_of_more_choices_than_are_read_is_seen_as_one() {
        let numbered = |count: usize| {
            let rest = (2..=count).map(|number| format!("   {number}. Option {number}\n"));
            format!(" Pick one\n ❯ 1. Option 1\n{}", rest.collect::<String>())
        };
        assert!(matches!(Seen::of(&numbered(CHOICES_MAX)), Seen::Menu(_)));
        assert_eq!(
            Seen::of(&numbered(CHOICES_MAX + 1)),
            Seen::TooMany(CHOICES_MAX + 1)
        );
    }

    #[test]
    fn a_choice_is_reached_by_moving_from_the_cursor() {
        let choices = menu(PERMISSION);
        assert_eq!(choices.moves_to(3, "No"), Ok(Moves::Down(3)));
        assert_eq!(choices.moves_to(0, "Yes"), Ok(Moves::Stay));
        let trust = menu(TRUST);
        assert_eq!(trust.moves_to(0, "No, exit"), Ok(Moves::Up(1)));
    }

    #[test]
    fn a_choice_that_changed_since_it_was_shown_is_refused() {
        let choices = menu(PERMISSION);
        assert_eq!(
            choices.moves_to(1, "No").unwrap_err(),
            r#"choice 2 is now "Yes, and always allow access to /tmp/claude-1000/permprobe/work from this project", not "No""#
        );
        assert_eq!(
            choices.moves_to(4, "No").unwrap_err(),
            "choice 5 is asked for, and the screen shows 4"
        );
    }

    #[test]
    fn only_the_last_screen_is_looked_at() {
        let old = format!("{TRUST}{}", "\n".repeat(SCREEN_LINES_MAX));
        assert_eq!(Seen::of(&old), Seen::Words);
    }

    #[test]
    fn codex_prompt_menu_is_parsed_and_navigated() {
        let codex_menu = " Run command?\n › 1. Yes, proceed\n   2. No, cancel\n";
        let Seen::Menu(choices) = Seen::of_style(codex_menu, PromptStyle::Codex) else {
            panic!("codex menu should parse as a menu");
        };
        assert_eq!(choices.asked, [" Run command?"]);
        assert_eq!(choices.labels, ["Yes, proceed", "No, cancel"]);
        assert_eq!(choices.moves_to(0, "Yes, proceed"), Ok(Moves::Stay));
        assert_eq!(choices.moves_to(1, "No, cancel"), Ok(Moves::Down(1)));
        assert_eq!(Seen::of_style("› ", PromptStyle::Codex), Seen::Words);
        assert_eq!(
            Seen::of_style(
                "› Ask Codex to do anything\n  ? for shortcuts\n",
                PromptStyle::Codex
            ),
            Seen::Words
        );
        assert_eq!(
            Seen::of_style(
                "› prior prompt\n\n Run command?\n › 1. Yes, proceed\n   2. No, cancel\n",
                PromptStyle::Codex
            ),
            Seen::Menu(Choices {
                labels: vec!["Yes, proceed".to_owned(), "No, cancel".to_owned()],
                at: 0,
                asked: vec![
                    "› prior prompt".to_owned(),
                    String::new(),
                    " Run command?".to_owned(),
                ],
            })
        );
        assert_eq!(
            Seen::of_style(
                " Run command?\n   1. Yes, proceed\n     runs cargo test\n › 2. No, cancel\n   Press enter to confirm or esc to cancel\n",
                PromptStyle::Codex
            ),
            Seen::Menu(Choices {
                labels: vec!["Yes, proceed".to_owned(), "No, cancel".to_owned()],
                at: 1,
                asked: vec![" Run command?".to_owned()],
            })
        );
        assert_eq!(Seen::of("› quoted text from Claude output\n"), Seen::Words);
    }

    #[test]
    fn the_cursor_is_as_wide_as_its_characters() {
        for cursor in [CLAUDE_CURSOR, CODEX_CURSOR] {
            assert_eq!(cursor.chars().count(), CURSOR_WIDTH);
        }
    }

    #[test]
    fn detects_claude_agy_and_codex_trust_and_mcp_prompts_without_false_positives() {
        assert_eq!(detect_trust_prompt(TRUST), Some(TrustPrompt::FolderTrust));
        assert_eq!(detect_trust_prompt(PERMISSION), None);
        assert_eq!(detect_trust_prompt(PROMPT), None);

        let claude_mcp_single = "\
────────────────────────────────────────
 New MCP server found in this project: dummy-test-mcp

 MCP servers may execute code or access system resources.

   Use this MCP server
   Use this and all future MCP servers in this project
 ❯ Continue without using this MCP server

 Enter to confirm · Esc to reject
";
        assert_eq!(
            detect_trust_prompt(claude_mcp_single),
            Some(TrustPrompt::McpApproval)
        );

        let claude_mcp_multi = "\
────────────────────────────────────────
 2 new MCP servers found in this project
 Select any you wish to enable.

 ❯ [✔] mcp-a
   [✔] mcp-b
   Enable selected

 Space to select · Esc to reject all
";
        assert_eq!(
            detect_trust_prompt(claude_mcp_multi),
            Some(TrustPrompt::McpApproval)
        );

        let agy_trust = "\
╭────────────────────────────────────────╮
│ Trust this folder?                     │
│                                        │
│ /home/lorenzo/Projects/misc/lune/feat  │
│                                        │
│ > Yes, I trust this folder             │
│   No, exit                             │
╰────────────────────────────────────────╯
";
        assert_eq!(
            detect_trust_prompt(agy_trust),
            Some(TrustPrompt::FolderTrust)
        );

        let codex_trust = "\
 Do you trust the contents of this directory?
 › 1. Yes, continue
   2. No, quit
";
        assert_eq!(
            detect_trust_prompt(codex_trust),
            Some(TrustPrompt::FolderTrust)
        );

        let folder_access = "Trust this folder? Codex can read, edit, and run files here,";
        let menu =
            format!("  Folder access\n  {folder_access}\n\n› 1. Trust and continue\n  2. Quit");
        assert_eq!(detect_trust_prompt(&menu), Some(TrustPrompt::FolderTrust));
        assert_eq!(
            detect_trust_prompt(&menu.replace('›', " ")),
            Some(TrustPrompt::FolderTrust)
        );
        assert_eq!(
            detect_trust_prompt_text(folder_access),
            Some(TrustPrompt::FolderTrust)
        );

        let diff_screen = "\
+    const HEADER: &str = \"Trust this folder?\";
+    const CHOICE: &str = \"Yes, I trust this folder\";
────────────────────────────────────────
❯
────────────────────────────────────────
";
        assert_eq!(detect_trust_prompt(diff_screen), None);

        let answered_above_prompt = "\
╭────────────────────────────────────────╮
│ Trust this folder?                     │
│ > Yes, I trust this folder             │
│   No, exit                             │
╰────────────────────────────────────────╯
────────────────────────────────────────
❯
────────────────────────────────────────
";
        assert_eq!(detect_trust_prompt(answered_above_prompt), None);

        assert_eq!(
            detect_trust_prompt_text("Error: workspace is not trusted"),
            Some(TrustPrompt::FolderTrust)
        );
        assert_eq!(
            detect_trust_prompt_text("+ const s = \"Yes, I trust this folder\";"),
            None
        );
    }

    #[test]
    fn codex_menu_enforces_choices_max_boundary() {
        let numbered = |count: usize| {
            let rest = (2..=count).map(|number| format!("   {number}. Option {number}\n"));
            format!(" Pick one\n › 1. Option 1\n{}", rest.collect::<String>())
        };
        let Seen::Menu(choices) = Seen::of_style(&numbered(CHOICES_MAX), PromptStyle::Codex) else {
            panic!("codex menu at CHOICES_MAX should parse as a menu");
        };
        assert_eq!(choices.labels().len(), CHOICES_MAX);
        assert_eq!(choices.at(), 0);
        assert_eq!(
            Seen::of_style(&numbered(CHOICES_MAX + 1), PromptStyle::Codex),
            Seen::TooMany(CHOICES_MAX + 1)
        );
    }

    #[test]
    fn codex_non_consecutive_cursors_fall_back_to_earlier_menu_or_words() {
        let fallback_from_orphan =
            " Run command?\n › 1. Yes, proceed\n   2. No, cancel\n\n › 2. Orphan line\n";
        assert_eq!(
            Seen::of_style(fallback_from_orphan, PromptStyle::Codex),
            Seen::Menu(Choices {
                labels: vec!["Yes, proceed".to_owned(), "No, cancel".to_owned()],
                at: 0,
                asked: vec![" Run command?".to_owned()],
            })
        );

        let fallback_from_singleton =
            " Run command?\n › 1. Yes, proceed\n   2. No, cancel\n\n › 1. Standalone item\n";
        assert_eq!(
            Seen::of_style(fallback_from_singleton, PromptStyle::Codex),
            Seen::Menu(Choices {
                labels: vec!["Yes, proceed".to_owned(), "No, cancel".to_owned()],
                at: 0,
                asked: vec![" Run command?".to_owned()],
            })
        );

        let missing_above = " Pick one\n   1. First\n › 3. Skipped\n";
        assert_eq!(
            Seen::of_style(missing_above, PromptStyle::Codex),
            Seen::Words
        );

        let missing_below = " Pick one\n › 1. First\n   3. Skipped\n";
        assert_eq!(
            Seen::of_style(missing_below, PromptStyle::Codex),
            Seen::Words
        );

        let stops_at_gap = " Pick one\n › 1. First\n   2. Second\n   4. Skipped\n";
        assert_eq!(
            Seen::of_style(stops_at_gap, PromptStyle::Codex),
            Seen::Menu(Choices {
                labels: vec!["First".to_owned(), "Second".to_owned()],
                at: 0,
                asked: vec![" Pick one".to_owned()],
            })
        );
    }

    #[test]
    fn pi_and_antigravity_menus_and_text_inputs_are_read() {
        let pi_menu = " Select an option\n → Approve once\n   Deny\n";
        let Seen::Menu(pi_choices) = Seen::of_style(pi_menu, PromptStyle::Pi) else {
            panic!("expected Pi menu");
        };
        assert_eq!(pi_choices.labels(), &["Approve once", "Deny"]);
        assert_eq!(pi_choices.at(), 0);
        assert_eq!(pi_choices.moves_to(1, "Deny"), Ok(Moves::Down(1)));
        assert_eq!(
            Seen::of_style("→ type a reply\n", PromptStyle::Pi),
            Seen::Words
        );
        assert_eq!(Seen::of_style("❯ \n", PromptStyle::Pi), Seen::Words);

        let agy_menu = " Run shell command?\n ● 1. Allow once\n   2. Allow always\n   3. Cancel\n";
        let Seen::Menu(agy_choices) = Seen::of_style(agy_menu, PromptStyle::Antigravity) else {
            panic!("expected Antigravity menu");
        };
        assert_eq!(
            agy_choices.labels(),
            &["Allow once", "Allow always", "Cancel"]
        );
        assert_eq!(agy_choices.at(), 0);
        assert_eq!(agy_choices.moves_to(2, "Cancel"), Ok(Moves::Down(2)));
        assert_eq!(
            Seen::of_style("> ask anything\n", PromptStyle::Antigravity),
            Seen::Words
        );
    }
}
