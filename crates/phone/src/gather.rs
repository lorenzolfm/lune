use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

use crate::core::tailnet_name;
use crate::model::{Agent, At, FlowAlert, Held, Machine, Model, Reached};
use crate::unanswered::Unanswered;

pub const MACHINES_MAX: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Watched {
    pub luned: String,
    pub reached: Reached,
    pub model: Option<Model>,
}

struct Luned {
    own: Machine,
    bridged: Vec<Machine>,
    inbox: Vec<Agent>,
    flows: Vec<FlowAlert>,
}

impl Luned {
    fn of(watched: Watched) -> Luned {
        let Watched {
            luned,
            reached,
            model,
        } = watched;
        let Model {
            machines,
            inbox,
            flows,
        } = model.unwrap_or(Model {
            machines: Vec::new(),
            inbox: Vec::new(),
            flows: Vec::new(),
        });
        let mut own = Machine {
            at: At::luned(&luned),
            name: luned,
            reached,
            held: Held::Untold,
        };
        let mut bridged: Vec<Machine> = Vec::with_capacity(machines.len().saturating_sub(1));
        for machine in machines {
            assert_eq!(
                machine.at.via, own.name,
                "a luned's model holds what that luned told"
            );
            if machine.at.on.is_none() {
                assert_eq!(machine.name, own.name);
                own.held = machine.held;
            } else {
                assert!(!machine.name.is_empty(), "a machine has a name");
                assert_ne!(machine.name, own.name);
                assert!(
                    bridged.iter().all(|told| told.name != machine.name),
                    "a luned tells each machine once"
                );
                let reached = if own.is_reached() {
                    machine.reached
                } else {
                    own.reached.clone()
                };
                bridged.push(Machine { reached, ..machine });
            }
        }
        let luned = Luned {
            own,
            bridged,
            inbox,
            flows,
        };
        for agent in &luned.inbox {
            assert!(
                luned.told(&agent.machine),
                "an agent runs on a machine its luned told"
            );
        }
        for flow in &luned.flows {
            assert!(
                luned.told(&flow.machine),
                "a flow runs on a machine its luned told"
            );
        }
        luned
    }

    fn told(&self, machine: &str) -> bool {
        self.own.name == machine || self.bridged.iter().any(|told| told.name == machine)
    }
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
    if one == other {
        return true;
    }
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

#[uniffi::export]
pub fn admitted(named: &str, watched: &[String]) -> Result<String, Unanswered> {
    let name = tailnet_name(named)?;
    assert!(!name.is_empty(), "a machine has a name");
    if let Some(same) = watched.iter().find(|it| same_machine(it, &name)) {
        let why = if *same == name {
            format!("the phone already watches {name}")
        } else {
            format!("{name} is the machine the phone watches as {same}")
        };
        return Err(Unanswered::refused(why));
    }
    if watched.len() < MACHINES_MAX {
        Ok(name)
    } else {
        Err(Unanswered::refused(format!(
            "the phone watches {MACHINES_MAX} machines at the most"
        )))
    }
}

#[uniffi::export]
#[must_use]
pub fn watchable(kept: &[String]) -> Vec<String> {
    let mut watched = Vec::with_capacity(kept.len().min(MACHINES_MAX));
    for named in kept {
        if watched.len() == MACHINES_MAX {
            break;
        }
        if let Ok(name) = admitted(named, &watched) {
            watched.push(name);
        }
    }
    assert!(watched.len() <= MACHINES_MAX);
    assert!(watched.len() <= kept.len());
    watched
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Teller<'a> {
    luned: usize,
    told: &'a str,
}

#[uniffi::export]
#[must_use]
pub fn gathered(watched: Vec<Watched>) -> Model {
    assert!(
        watched.len() <= MACHINES_MAX,
        "the phone watches {MACHINES_MAX} machines at the most"
    );
    let luneds: Vec<Luned> = watched.into_iter().map(Luned::of).collect();
    let luneds_named: HashSet<&str> = luneds.iter().map(|it| it.own.name.as_str()).collect();
    assert_eq!(
        luneds_named.len(),
        luneds.len(),
        "each luned is watched once"
    );
    let mut machines: Vec<Machine> = Vec::with_capacity(luneds.len());
    let mut tellers: Vec<Teller<'_>> = Vec::with_capacity(luneds.len());
    let mut bridges_taken: HashSet<&At> = HashSet::new();
    for (index, luned) in luneds.iter().enumerate() {
        let bridge = if luned.own.is_reached() {
            None
        } else {
            luneds
                .iter()
                .enumerate()
                .flat_map(|(teller, other)| other.bridged.iter().map(move |far| (teller, far)))
                .filter(|(_, far)| far.is_reached())
                .filter(|(_, far)| !bridges_taken.contains(&far.at))
                .find(|(_, far)| same_machine(&far.name, &luned.own.name))
        };
        if let Some((teller, far)) = bridge {
            assert_ne!(teller, index, "a luned out of reach bridges to nothing");
            bridges_taken.insert(&far.at);
            machines.push(far.clone().shown_as(&luned.own.name));
            tellers.push(Teller {
                luned: teller,
                told: &far.name,
            });
        } else {
            machines.push(luned.own.clone());
            tellers.push(Teller {
                luned: index,
                told: &luned.own.name,
            });
        }
    }
    let watched_count = machines.len();
    assert_eq!(watched_count, luneds.len());
    for (teller, luned) in luneds.iter().enumerate() {
        for far in &luned.bridged {
            let is_watched = luneds
                .iter()
                .any(|it| same_machine(&it.own.name, &far.name));
            if is_watched {
                continue;
            }
            assert!(!bridges_taken.contains(&far.at));
            let teller = Teller {
                luned: teller,
                told: &far.name,
            };
            let listed = (watched_count..machines.len())
                .find(|&listed| same_machine(&machines[listed].name, &far.name));
            match listed {
                None => {
                    machines.push(far.clone());
                    tellers.push(teller);
                }
                Some(listed) => {
                    if machines[listed].is_reached() {
                        continue;
                    }
                    if far.is_reached() {
                        let name = machines[listed].name.clone();
                        machines[listed] = far.clone().shown_as(&name);
                        tellers[listed] = teller;
                    }
                }
            }
        }
    }
    assert_eq!(machines.len(), tellers.len());
    let names: HashSet<&str> = machines.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names.len(), machines.len(), "each machine is shown once");
    let routes: HashSet<&At> = machines.iter().map(|it| &it.at).collect();
    assert_eq!(
        routes.len(),
        machines.len(),
        "each route reaches one machine"
    );
    let shown_as: HashMap<Teller<'_>, &str> = tellers
        .iter()
        .zip(&machines)
        .map(|(&teller, machine)| (teller, machine.name.as_str()))
        .collect();
    assert_eq!(shown_as.len(), machines.len());
    let mut inbox = Vec::new();
    let mut flows = Vec::new();
    for (index, luned) in luneds.iter().enumerate() {
        let shown = |told: &str| {
            let teller = Teller { luned: index, told };
            shown_as.get(&teller).copied()
        };
        for agent in &luned.inbox {
            if let Some(machine) = shown(&agent.machine) {
                inbox.push(agent.on_machine(machine));
            }
        }
        for flow in &luned.flows {
            if let Some(machine) = shown(&flow.machine) {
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
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::model::Status;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn agent(machine: &str, name: &str, since: u64) -> Agent {
        Agent {
            machine: machine.to_owned(),
            terminal: None,
            name: name.to_owned(),
            placed: None,
            status: Status::Busy,
            since: Some(at(since)),
        }
    }

    fn machine(at: &At, reached: Reached) -> Machine {
        Machine {
            name: at.on.clone().unwrap_or_else(|| at.via.clone()),
            at: at.clone(),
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

    fn told(luned: &str, far: &[(&str, Reached)], agents: &[(Option<&str>, &str, u64)]) -> Model {
        let mut machines = vec![machine(&At::luned(luned), Reached::Reached)];
        for (on, reached) in far {
            machines.push(machine(&bridged(luned, on), reached.clone()));
        }
        let inbox = agents
            .iter()
            .map(|&(on, name, since)| agent(on.unwrap_or(luned), name, since))
            .collect();
        Model::newest_first(machines, inbox, Vec::new())
    }

    fn heard(luned: &str, model: Model) -> Watched {
        Watched {
            luned: luned.to_owned(),
            reached: Reached::Reached,
            model: Some(model),
        }
    }

    fn lost(luned: &str, model: Option<Model>) -> Watched {
        Watched {
            luned: luned.to_owned(),
            reached: unreached(),
            model,
        }
    }

    fn reaching(luned: &str) -> Watched {
        Watched {
            luned: luned.to_owned(),
            reached: Reached::Reaching,
            model: None,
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
            reaching("desk"),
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
    fn a_bridge_shows_one_machine_when_two_watched_names_could_be_its_machine() {
        let mac = told(
            "mac",
            &[("lorenzo@nixos", Reached::Reached)],
            &[(Some("lorenzo@nixos"), "fix", 40)],
        );
        let model = gathered(vec![
            reaching("nixos.lan"),
            reaching("nixos.tail174781.ts.net"),
            heard("mac", mac),
        ]);
        let own = At::luned("nixos.tail174781.ts.net");
        assert_eq!(
            shown(&model),
            [
                (
                    "nixos.lan",
                    &bridged("mac", "lorenzo@nixos"),
                    &Reached::Reached
                ),
                ("nixos.tail174781.ts.net", &own, &Reached::Reaching),
                ("mac", &At::luned("mac"), &Reached::Reached),
            ]
        );
        assert_eq!(rows(&model), [("nixos.lan", "fix")]);

        let mac = told("mac", &[("lorenzo@nixos", Reached::Reached)], &[]);
        let twice = gathered(vec![
            reaching("nixos"),
            reaching("nixos.tail174781.ts.net"),
            heard("mac", mac),
        ]);
        let names: Vec<&str> = twice.machines.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["nixos", "nixos.tail174781.ts.net", "mac"]);
        assert_eq!(twice.machines[0].at, bridged("mac", "lorenzo@nixos"));
        assert_eq!(twice.machines[1].at, own);
    }

    #[test]
    fn a_machine_two_luneds_bridge_to_is_shown_once_through_one_that_reaches_it() {
        let unreached_far = Reached::Unreached {
            why: "ssh ended".to_owned(),
            since: None,
        };
        let nixos = told("nixos", &[("me@vps", unreached_far.clone())], &[]);
        let mac = told(
            "mac",
            &[("vps.example.com", Reached::Reached)],
            &[(Some("vps.example.com"), "deploy", 7)],
        );
        let model = gathered(vec![
            heard("nixos", nixos.clone()),
            heard("mac", mac.clone()),
        ]);
        let through = bridged("mac", "vps.example.com");
        assert_eq!(
            shown(&model),
            [
                ("nixos", &At::luned("nixos"), &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
                ("me@vps", &through, &Reached::Reached),
            ]
        );
        assert_eq!(rows(&model), [("me@vps", "deploy")]);

        let down = told("mac", &[("vps.example.com", unreached_far.clone())], &[]);
        let model = gathered(vec![heard("nixos", nixos), heard("mac", down)]);
        assert_eq!(
            shown(&model)[2],
            ("me@vps", &bridged("nixos", "me@vps"), &unreached_far),
            "the machine keeps its name whichever luned shows it"
        );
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
            ("lorenzo@", "lorenzo@"),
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

    #[test]
    fn the_phone_admits_a_machine_once_and_no_more_than_it_can_watch() {
        let watched = vec!["nixos".to_owned(), "mac".to_owned()];
        assert_eq!(admitted(" vps ", &watched).unwrap(), "vps");
        let refused = |named: &str| admitted(named, &watched).unwrap_err().why().to_owned();
        assert_eq!(refused("mac"), "the phone already watches mac");
        assert_eq!(
            refused("nixos.tail174781.ts.net"),
            "nixos.tail174781.ts.net is the machine the phone watches as nixos"
        );
        assert_eq!(refused("a b"), "\"a b\" names no machine");

        let full: Vec<String> = (0..MACHINES_MAX).map(|n| format!("host-{n}")).collect();
        assert_eq!(
            admitted("one-more", &full).unwrap_err().why(),
            "the phone watches 16 machines at the most"
        );
        let room = &full[..MACHINES_MAX - 1];
        assert_eq!(admitted("one-more", room).unwrap(), "one-more");

        let mut kept = vec!["nixos".to_owned(), "NixOS".to_owned(), "a b".to_owned()];
        kept.extend(full.clone());
        let watchable = watchable(&kept);
        assert_eq!(watchable.len(), MACHINES_MAX);
        assert_eq!(watchable[0], "nixos");
        assert_eq!(watchable[1..], full[..MACHINES_MAX - 1]);
    }
}
