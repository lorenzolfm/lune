use std::num::NonZeroU32;

use crate::v1::{Need, NeedDoneResponse};

pub const MAIN: &str = "main";
pub const OPEN_MAX: usize = 64;
pub const TEXT_MAX: usize = 1024;

pub fn open(needs: &[Need]) -> impl Iterator<Item = (NonZeroU32, &Need)> {
    let bounded = if needs.len() <= OPEN_MAX { needs } else { &[] };
    bounded.iter().filter_map(move |need| {
        let id = NonZeroU32::new(need.id)?;
        let valid = [&need.project, &need.what, &need.action]
            .into_iter()
            .all(|text| text.len() <= TEXT_MAX && !text.trim().is_empty());
        if !valid || bounded.iter().filter(|other| other.id == need.id).count() != 1 {
            return None;
        }
        Some((id, need))
    })
}

pub fn confirmed(reply: &NeedDoneResponse, id: NonZeroU32) -> Result<(), String> {
    match &reply.need {
        Some(need) if need.id == id.get() => Ok(()),
        Some(need) => Err(format!(
            "luned marked need {} done instead of {id}",
            need.id
        )),
        None => Err(format!("luned did not confirm marking need {id} done")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unambiguous_open_needs_are_actionable() {
        let need = |id| Need {
            id,
            project: MAIN.to_owned(),
            what: "disk full".to_owned(),
            action: "free space".to_owned(),
            since: None,
        };
        let rows = [need(1), need(2), need(0), need(1)];
        let ids: Vec<_> = open(&rows).map(|(id, _)| id.get()).collect();
        assert_eq!(ids, [2]);
        let mut full: Vec<_> = (1..=OPEN_MAX)
            .map(|id| need(u32::try_from(id).unwrap()))
            .collect();
        assert_eq!(open(&full).count(), OPEN_MAX);
        full.push(need(u32::MAX));
        assert_eq!(open(&full).count(), 0);
        let mut long = need(1);
        long.what = "a".repeat(TEXT_MAX + 1);
        assert_eq!(open(&[long]).count(), 0);
    }

    #[test]
    fn completion_must_confirm_the_requested_need() {
        let reply = NeedDoneResponse {
            need: Some(Need {
                id: 1,
                ..Need::default()
            }),
        };
        assert!(confirmed(&reply, NonZeroU32::MIN).is_ok());
        assert!(confirmed(&reply, NonZeroU32::new(2).unwrap()).is_err());
        assert!(confirmed(&NeedDoneResponse::default(), NonZeroU32::MIN).is_err());
    }
}
