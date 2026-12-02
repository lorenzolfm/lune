use crate::github::WorkNumber;

pub const LISTED_MAX: usize = 50;

pub const LABELS_MAX: usize = 16;

pub const TITLE_BYTES_MAX: usize = 1024;

pub const NAME_BYTES_MAX: usize = 256;

const _: () = assert!(LISTED_MAX > 0);
const _: () = assert!(LABELS_MAX > 0);
const _: () = assert!(TITLE_BYTES_MAX > 0);
const _: () = assert!(NAME_BYTES_MAX > 0);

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

pub fn check_title(numbered: WorkNumber, title: &str) -> Result<(), String> {
    if title.len() <= TITLE_BYTES_MAX {
        return Ok(());
    }
    Err(format!(
        "{numbered} has a title longer than {TITLE_BYTES_MAX} bytes"
    ))
}

pub fn check_name(numbered: WorkNumber, what: &str, name: &str) -> Result<(), String> {
    assert!(!what.is_empty(), "checked field name must be non-empty");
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
    use std::num::NonZeroU32;

    use super::{NAME_BYTES_MAX, TITLE_BYTES_MAX, WorkNumber, check_name, check_title};

    #[test]
    fn check_title_and_name_prefix_errors_by_kind() {
        let seven = NonZeroU32::new(7).unwrap();
        let issue = WorkNumber::issue(seven);
        let pull = WorkNumber::pull(seven);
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

        assert_eq!(check_name(pull, "its branch", "main"), Ok(()));
        assert_eq!(
            check_name(issue, "a label", ""),
            Err("#7: a label is empty".to_owned())
        );
        assert_eq!(
            check_name(pull, "its branch", &too_long_name),
            Err(format!(
                "!7: its branch is longer than {NAME_BYTES_MAX} bytes"
            ))
        );
    }

    #[test]
    #[should_panic(expected = "checked field name must be non-empty")]
    fn check_name_rejects_empty_field_label() {
        let seven = NonZeroU32::new(7).unwrap();
        let _ = check_name(WorkNumber::pull(seven), "", "main");
    }
}
