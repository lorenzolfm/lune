use crate::github::{IssueNumber, PullNumber, WorkNumber};

pub const LISTED_MAX: usize = 50;

pub const LABELS_MAX: usize = 16;

pub const TITLE_BYTES_MAX: usize = 1024;

pub const NAME_BYTES_MAX: usize = 256;

const _: () = assert!(LISTED_MAX > 0);
const _: () = assert!(LABELS_MAX > 0);
const _: () = assert!(TITLE_BYTES_MAX > 0);
const _: () = assert!(NAME_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkField {
    Label(IssueNumber),
    Branch(PullNumber),
    Author(PullNumber),
}

impl WorkField {
    const fn number(self) -> WorkNumber {
        match self {
            WorkField::Label(number) => WorkNumber::Issue(number),
            WorkField::Branch(number) | WorkField::Author(number) => WorkNumber::Pull(number),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            WorkField::Label(_) => "a label",
            WorkField::Branch(_) => "its branch",
            WorkField::Author(_) => "its author",
        }
    }
}

pub fn check_full(kind: &str, listed: usize, more: bool) -> Result<(), String> {
    if listed > LISTED_MAX {
        return Err(format!("at most {LISTED_MAX} {kind}"));
    }
    if more && listed < LISTED_MAX {
        return Err(format!(
            "{listed} {kind} are listed of more, where {LISTED_MAX} would be"
        ));
    }
    Ok(())
}

pub fn check_title(numbered: impl Into<WorkNumber>, title: &str) -> Result<(), String> {
    if title.len() <= TITLE_BYTES_MAX {
        return Ok(());
    }
    let numbered = numbered.into();
    Err(format!(
        "{numbered} has a title longer than {TITLE_BYTES_MAX} bytes"
    ))
}

pub fn check_name(field: WorkField, name: &str) -> Result<(), String> {
    let (numbered, what) = (field.number(), field.label());
    if name.is_empty() {
        return Err(format!("{numbered}: {what} is empty"));
    }
    if name.len() > NAME_BYTES_MAX {
        return Err(format!(
            "{numbered}: {what} is longer than {NAME_BYTES_MAX} bytes"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        IssueNumber, NAME_BYTES_MAX, PullNumber, TITLE_BYTES_MAX, WorkField, check_name,
        check_title,
    };

    #[test]
    fn check_title_and_name_prefix_errors_by_kind() {
        let issue = IssueNumber::of(7).unwrap();
        let pull = PullNumber::of(7).unwrap();
        let too_long_title = "a".repeat(TITLE_BYTES_MAX + 1);
        let too_long_name = "b".repeat(NAME_BYTES_MAX + 1);

        assert_eq!(check_title(issue, "ok"), Ok(()));
        assert_eq!(
            check_title(issue, &too_long_title),
            Err(format!(
                "#7 has a title longer than {TITLE_BYTES_MAX} bytes"
            ))
        );
        assert_eq!(
            check_title(pull, &too_long_title),
            Err(format!(
                "!7 has a title longer than {TITLE_BYTES_MAX} bytes"
            ))
        );

        assert_eq!(check_name(WorkField::Branch(pull), "main"), Ok(()));
        assert_eq!(
            check_name(WorkField::Label(issue), ""),
            Err("#7: a label is empty".to_owned())
        );
        assert_eq!(
            check_name(WorkField::Branch(pull), &too_long_name),
            Err(format!(
                "!7: its branch is longer than {NAME_BYTES_MAX} bytes"
            ))
        );
        assert_eq!(
            check_name(WorkField::Author(pull), ""),
            Err("!7: its author is empty".to_owned())
        );
    }
}
