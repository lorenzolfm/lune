use std::collections::HashMap;
use std::net::IpAddr;
use std::time::SystemTime;

use crate::model::{Agent, At, FlowAlert, Held, Machine, Model, Reached};

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Watched {
    pub host: String,
    pub told: Told,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Told {
    Nothing,
    Model {
        model: Model,
    },
    Lost {
        model: Option<Model>,
        why: String,
        since: Option<SystemTime>,
    },
}

struct Luned {
    own: Machine,
    bridged: Vec<Machine>,
    inbox: Vec<Agent>,
    flows: Vec<FlowAlert>,
}

impl Luned {
    fn of(watched: Watched) -> Luned {
        let Watched { host, told } = watched;
        let (reached, model) = match told {
            Told::Nothing => (Reached::Reaching, None),
            Told::Model { model } => (Reached::Reached, Some(model)),
            Told::Lost { model, why, since } => (Reached::Unreached { why, since }, model),
        };
        let own = At::luned(&host);
        let Model {
            machines,
            inbox,
            flows,
        } = model.unwrap_or(Model {
            machines: Vec::new(),
            inbox: Vec::new(),
            flows: Vec::new(),
        });
        let mut held = Held::Untold;
        let mut bridged = Vec::with_capacity(machines.len().saturating_sub(1));
        for machine in machines {
            assert_eq!(
                machine.at.via, host,
                "a luned's model holds what that luned told"
            );
            if machine.at == own {
                held = machine.held;
                continue;
            }
            let reached = match &reached {
                Reached::Reached => machine.reached,
                Reached::Reaching | Reached::Unreached { .. } => reached.clone(),
            };
            bridged.push(Machine { reached, ..machine });
        }
        Luned {
            own: Machine {
                at: own,
                name: host,
                reached,
                held,
            },
            bridged,
            inbox,
            flows,
        }
    }
}

fn reached(machine: &Machine) -> bool {
    matches!(machine.reached, Reached::Reached)
}

fn host_of(destination: &str) -> &str {
    let (authority, uri) = match destination.strip_prefix("ssh://") {
        Some(uri) => (uri.split('/').next().unwrap_or_default(), true),
        None => (destination, false),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed
            .split_once(']')
            .map_or(bracketed, |(host, _)| host),
        None if uri => host.split_once(':').map_or(host, |(host, _)| host),
        None => host,
    };
    host.strip_suffix('.').unwrap_or(host)
}

fn same_machine(one: &str, other: &str) -> bool {
    let (one, other) = (host_of(one), host_of(other));
    if one.is_empty() || other.is_empty() {
        return false;
    }
    if one.eq_ignore_ascii_case(other) {
        return true;
    }
    let address = |host: &str| host.parse::<IpAddr>().is_ok();
    if address(one) || address(other) {
        return false;
    }
    let (short, full) = match (one.split_once('.'), other.split_once('.')) {
        (None, Some((label, _))) => (one, label),
        (Some((label, _)), None) => (other, label),
        (None, None) | (Some(_), Some(_)) => return false,
    };
    short.eq_ignore_ascii_case(full)
}

fn names(machine: &Machine) -> &str {
    machine.at.on.as_deref().unwrap_or(&machine.at.via)
}

#[uniffi::export]
#[must_use]
pub fn gathered(watched: Vec<Watched>) -> Model {
    let luneds: Vec<Luned> = watched.into_iter().map(Luned::of).collect();
    let mut machines: Vec<Machine> = Vec::new();
    for luned in &luneds {
        let bridge = luneds
            .iter()
            .flat_map(|other| &other.bridged)
            .find(|bridged| reached(bridged) && same_machine(names(bridged), &luned.own.name));
        let shown = match bridge {
            Some(bridge) if !reached(&luned.own) => Machine {
                name: luned.own.name.clone(),
                ..bridge.clone()
            },
            Some(_) | None => luned.own.clone(),
        };
        machines.push(shown);
    }
    let watched_count = machines.len();
    for bridged in luneds.iter().flat_map(|luned| &luned.bridged) {
        let same = |shown: &Machine| same_machine(names(shown), names(bridged));
        if luneds.iter().any(|luned| same(&luned.own)) {
            continue;
        }
        match machines[watched_count..].iter_mut().find(|it| same(it)) {
            Some(shown) if !reached(shown) && reached(bridged) => *shown = bridged.clone(),
            Some(_) => {}
            None => machines.push(bridged.clone()),
        }
    }
    let shown: HashMap<&At, &str> = machines
        .iter()
        .map(|machine| (&machine.at, machine.name.as_str()))
        .collect();
    assert_eq!(shown.len(), machines.len(), "each machine is shown once");
    let mut inbox = Vec::new();
    let mut flows = Vec::new();
    for luned in &luneds {
        for agent in &luned.inbox {
            if let Some(&machine) = shown.get(&agent.at) {
                inbox.push(Agent {
                    machine: machine.to_owned(),
                    ..agent.clone()
                });
            }
        }
        for flow in &luned.flows {
            if let Some(&machine) = shown.get(&flow.at) {
                flows.push(FlowAlert {
                    machine: machine.to_owned(),
                    ..flow.clone()
                });
            }
        }
    }
    Model::newest_first(machines, inbox, flows)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::model::Status;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn agent(at: &At, name: &str, since: u64) -> Agent {
        Agent {
            at: at.clone(),
            machine: at.on.clone().unwrap_or_else(|| at.via.clone()),
            terminal: None,
            name: name.to_owned(),
            placed: None,
            status: Status::Busy,
            since: Some(self::at(since)),
        }
    }

    fn machine(at: &At, reached: Reached) -> Machine {
        Machine {
            at: at.clone(),
            name: at.on.clone().unwrap_or_else(|| at.via.clone()),
            reached,
            held: Held::Kept {
                projects: Vec::new(),
            },
        }
    }

    fn bridged(via: &str, on: &str) -> At {
        At {
            via: via.to_owned(),
            on: Some(on.to_owned()),
        }
    }

    fn told(host: &str, far: &[(&str, Reached)], agents: &[(Option<&str>, &str, u64)]) -> Model {
        let route = |on: Option<&str>| match on {
            Some(on) => bridged(host, on),
            None => At::luned(host),
        };
        let mut machines = vec![machine(&At::luned(host), Reached::Reached)];
        for (on, reached) in far {
            machines.push(machine(&bridged(host, on), reached.clone()));
        }
        let inbox = agents
            .iter()
            .map(|&(on, name, since)| agent(&route(on), name, since))
            .collect();
        Model::newest_first(machines, inbox, Vec::new())
    }

    fn heard(host: &str, model: Model) -> Watched {
        Watched {
            host: host.to_owned(),
            told: Told::Model { model },
        }
    }

    fn lost(host: &str, model: Option<Model>) -> Watched {
        Watched {
            host: host.to_owned(),
            told: Told::Lost {
                model,
                why: "luned is out of reach".to_owned(),
                since: Some(at(50)),
            },
        }
    }

    fn rows(model: &Model) -> Vec<(&str, &str)> {
        model
            .inbox
            .iter()
            .map(|agent| (agent.machine.as_str(), agent.name.as_str()))
            .collect()
    }

    fn shown(model: &Model) -> Vec<(&str, &At, &Reached)> {
        model
            .machines
            .iter()
            .map(|it| (it.name.as_str(), &it.at, &it.reached))
            .collect()
    }

    fn unreached() -> Reached {
        Reached::Unreached {
            why: "luned is out of reach".to_owned(),
            since: Some(at(50)),
        }
    }

    #[test]
    fn the_luneds_watched_make_one_inbox_newest_first_with_each_machine_once() {
        let nixos = told("nixos", &[], &[(None, "review", 10), (None, "fix", 40)]);
        let mac = told(
            "mac",
            &[("lorenzo@nixos", Reached::Reached)],
            &[
                (None, "ios", 30),
                (Some("lorenzo@nixos"), "review", 10),
                (Some("lorenzo@nixos"), "fix", 40),
            ],
        );
        let model = gathered(vec![heard("nixos", nixos), heard("mac", mac)]);
        assert_eq!(
            shown(&model),
            [
                ("nixos", &At::luned("nixos"), &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
            ]
        );
        assert_eq!(
            rows(&model),
            [("nixos", "fix"), ("mac", "ios"), ("nixos", "review")]
        );
    }

    #[test]
    fn a_machine_out_of_reach_stays_listed_with_what_it_last_told() {
        let nixos = told("nixos", &[], &[(None, "fix", 40)]);
        let mac = told("mac", &[("vps", Reached::Reached)], &[(None, "ios", 30)]);
        let watched = vec![
            heard("nixos", nixos),
            lost("mac", Some(mac)),
            lost("laptop", None),
            Watched {
                host: "desk".to_owned(),
                told: Told::Nothing,
            },
        ];
        let model = gathered(watched);
        assert_eq!(
            shown(&model),
            [
                ("nixos", &At::luned("nixos"), &Reached::Reached),
                ("mac", &At::luned("mac"), &unreached()),
                ("laptop", &At::luned("laptop"), &unreached()),
                ("desk", &At::luned("desk"), &Reached::Reaching),
                ("vps", &bridged("mac", "vps"), &unreached()),
            ]
        );
        assert_eq!(rows(&model), [("nixos", "fix"), ("mac", "ios")]);
        let kept = Held::Kept {
            projects: Vec::new(),
        };
        let held: Vec<&Held> = model.machines.iter().map(|it| &it.held).collect();
        assert_eq!(held, [&kept, &kept, &Held::Untold, &Held::Untold, &kept]);
    }

    #[test]
    fn a_machine_the_phone_cannot_reach_shows_through_a_bridge_that_can() {
        let stale = told("nixos", &[], &[(None, "stale", 5)]);
        let mac = told(
            "mac",
            &[("lorenzo@nixos", Reached::Reached)],
            &[(Some("lorenzo@nixos"), "fix", 40)],
        );
        let through = bridged("mac", "lorenzo@nixos");
        let model = gathered(vec![lost("nixos", Some(stale)), heard("mac", mac.clone())]);
        assert_eq!(
            shown(&model),
            [
                ("nixos", &through, &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
            ]
        );
        assert_eq!(rows(&model), [("nixos", "fix")]);

        let neither = gathered(vec![lost("nixos", None), lost("mac", Some(mac))]);
        assert_eq!(
            shown(&neither),
            [
                ("nixos", &At::luned("nixos"), &unreached()),
                ("mac", &At::luned("mac"), &unreached()),
            ]
        );
        assert_eq!(rows(&neither), []);
    }

    #[test]
    fn a_machine_two_luneds_bridge_to_is_shown_once_through_one_that_reaches_it() {
        let unreached_far = Reached::Unreached {
            why: "ssh ended".to_owned(),
            since: None,
        };
        let nixos = told("nixos", &[("me@vps", unreached_far)], &[]);
        let mac = told(
            "mac",
            &[("vps.example.com", Reached::Reached)],
            &[(Some("vps.example.com"), "deploy", 7)],
        );
        let model = gathered(vec![heard("nixos", nixos), heard("mac", mac)]);
        let through = bridged("mac", "vps.example.com");
        assert_eq!(
            shown(&model),
            [
                ("nixos", &At::luned("nixos"), &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
                ("vps.example.com", &through, &Reached::Reached),
            ]
        );
        assert_eq!(rows(&model), [("vps.example.com", "deploy")]);
    }

    #[test]
    fn two_names_are_one_machine_when_a_short_name_is_the_other_s_first_label() {
        let same = [
            ("nixos", "lorenzo@nixos"),
            ("nixos", "NixOS"),
            ("nixos.tail174781.ts.net", "lorenzo@nixos"),
            ("nixos", "ssh://lorenzo@nixos.tail174781.ts.net:22/"),
            ("nixos.tail174781.ts.net.", "nixos.tail174781.ts.net"),
            ("100.64.0.7", "lorenzo@100.64.0.7"),
            ("[fd7a::7]", "lorenzo@[fd7a::7]"),
            ("fd7a::7", "ssh://lorenzo@[fd7a::7]:22"),
        ];
        for (one, other) in same {
            assert!(same_machine(one, other), "{one} is {other}");
            assert!(same_machine(other, one), "{other} is {one}");
        }
        let different = [
            ("nixos", "lorenzo@mac"),
            ("nixos", "nixos2"),
            ("nixos.lan", "nixos.tail174781.ts.net"),
            ("100.64.0.7", "100.64.0.8"),
            ("100", "100.64.0.7"),
            ("", "lorenzo@"),
        ];
        for (one, other) in different {
            assert!(!same_machine(one, other), "{one} is not {other}");
            assert!(!same_machine(other, one), "{other} is not {one}");
        }
    }
}
