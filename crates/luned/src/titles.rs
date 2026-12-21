use lune_protocol::said::Said;

use crate::api;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Titled {
    pub topic: Option<Said>,
}

impl Titled {
    pub(crate) fn to_api(&self) -> api::Titled {
        api::Titled {
            topic: self.topic.clone().map(String::from),
        }
    }
}

const GENERIC_TITLE: &str = "Claude Code";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parsed<'a> {
    Plain,
    Agent(Option<&'a str>),
}

fn parse(title: &str) -> Parsed<'_> {
    let mut chars = title.trim().chars();
    let Some(glyph) = chars.next() else {
        return Parsed::Plain;
    };
    let agent = matches!(glyph, '✳' | '◐' | '◑' | '✢' | '✶' | '✻' | '✽' | '·')
        || ('\u{2800}'..='\u{28ff}').contains(&glyph);
    if !agent {
        return Parsed::Plain;
    }
    let topic = Some(chars.as_str().trim_start())
        .filter(|topic| !topic.is_empty() && *topic != GENERIC_TITLE);
    Parsed::Agent(topic)
}

pub(crate) fn titled(title: &str) -> Option<Titled> {
    match parse(title) {
        Parsed::Plain => None,
        Parsed::Agent(topic) => Some(Titled {
            topic: topic.map(str::to_owned).and_then(Said::new),
        }),
    }
}

pub(crate) fn matches_titled(titled: Option<&Titled>, title: &str) -> bool {
    match (titled, parse(title)) {
        (None, Parsed::Plain) => true,
        (Some(titled), Parsed::Agent(topic)) => titled.topic.as_deref() == topic,
        (None, Parsed::Agent(_)) | (Some(_), Parsed::Plain) => false,
    }
}
