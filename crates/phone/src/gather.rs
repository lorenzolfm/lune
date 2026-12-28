use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;

use lune_protocol::machine::{MachineId, host_of};
use lune_protocol::telemetry::AgentUsage;

use crate::core::tailnet_name;
use crate::marks::{self, Tally, Visited, Visits};
use crate::model::{
    Agent, At, Harness, Held, LaunchWarning, Machine, Model, Need, Reached, Seated, Telling,
};
use crate::unanswered::Unanswered;

pub const MACHINES_MAX: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Watched {
    pub luned: String,
    pub reached: Reached,
    pub known: Option<u64>,
    pub telling: Option<Arc<Telling>>,
}

struct Route<'a> {
    id: Option<MachineId>,
    machine: Machine,
    agents: &'a [Agent],
    needs: &'a [Need],
    launch_warnings: &'a [LaunchWarning],
    usage: &'a [(Harness, AgentUsage)],
}

impl<'a> Route<'a> {
    fn own(watched: &'a Watched) -> Route<'a> {
        let known = watched.known.and_then(MachineId::of);
        let Some(telling) = &watched.telling else {
            return Route {
                id: known,
                machine: Machine {
                    at: At::luned(&watched.luned),
                    name: watched.luned.clone(),
                    reached: watched.reached.clone(),
                    main_orchestrator: None,
                    held: Held::Untold,
                    tally: Tally::default(),
                },
                agents: &[],
                needs: &[],
                launch_warnings: &[],
                usage: &[],
            };
        };
        let own = &telling.own;
        assert_eq!(
            own.machine.name, watched.luned,
            "a telling is watched under the name of the luned that told it"
        );
        Route {
            id: own.id.or(known),
            machine: Machine {
                reached: watched.reached.clone(),
                ..own.machine.clone()
            },
            agents: &own.agents,
            needs: &own.needs,
            launch_warnings: &own.launch_warnings,
            usage: &own.usage,
        }
    }

    fn bridged(reached: &Reached, far: &'a Seated) -> Route<'a> {
        let reached = match reached {
            Reached::Reached => far.machine.reached.clone(),
            Reached::Reaching | Reached::Unreached { .. } => reached.clone(),
        };
        Route {
            id: far.id,
            machine: Machine {
                reached,
                ..far.machine.clone()
            },
            agents: &far.agents,
            needs: &far.needs,
            launch_warnings: &far.launch_warnings,
            usage: &far.usage,
        }
    }

    fn is(&self, id: Option<MachineId>, names: &[&str]) -> bool {
        match (self.id, id) {
            (Some(one), Some(other)) => one == other,
            (None, _) | (_, None) => names.iter().any(|name| same_name(&self.machine.name, name)),
        }
    }
}

struct Group<'a> {
    id: Option<MachineId>,
    members: Vec<usize>,
    names: Vec<&'a str>,
}

fn same_name(one: &str, other: &str) -> bool {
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
#[must_use]
pub fn matched_host(named: &str, watched: &[String]) -> Option<String> {
    let name = tailnet_name(named).ok()?;
    watched.iter().find(|it| same_name(it, &name)).cloned()
}

#[uniffi::export]
pub fn admitted(named: &str, watched: &[String]) -> Result<String, Unanswered> {
    let name = tailnet_name(named)?;
    assert!(!name.is_empty(), "a machine has a name");
    if let Some(same) = watched.iter().find(|it| same_name(it, &name)) {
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

fn through(far: &Machine) -> String {
    let on = far.at.on.as_deref().unwrap_or(&far.name);
    format!("{on} through {}", far.at.via)
}

#[uniffi::export]
#[must_use]
pub fn gathered(watched: &[Watched], visits: &Visits) -> Model {
    assert!(
        watched.len() <= MACHINES_MAX,
        "the phone watches {MACHINES_MAX} machines at the most"
    );
    let luneds_named: HashSet<&str> = watched.iter().map(|it| it.luned.as_str()).collect();
    assert_eq!(
        luneds_named.len(),
        watched.len(),
        "each luned is watched once"
    );
    let owns: Vec<Route<'_>> = watched.iter().map(Route::own).collect();
    let bridges: Vec<Route<'_>> = watched
        .iter()
        .filter_map(|it| Some((&it.reached, it.telling.as_ref()?)))
        .flat_map(|(reached, telling)| {
            telling
                .bridged
                .iter()
                .map(move |far| Route::bridged(reached, far))
        })
        .collect();

    let mut groups: Vec<Group<'_>> = Vec::with_capacity(owns.len());
    for (index, own) in owns.iter().enumerate() {
        let listed = own.id.and_then(|id| {
            groups
                .iter()
                .position(|group: &Group<'_>| group.id == Some(id))
        });
        match listed {
            Some(listed) => {
                groups[listed].members.push(index);
                groups[listed].names.push(&own.machine.name);
            }
            None => groups.push(Group {
                id: own.id,
                members: vec![index],
                names: vec![&own.machine.name],
            }),
        }
    }
    assert!(!groups.iter().any(|group| group.members.is_empty()));
    assert!(groups.len() <= owns.len());

    let owner = |far: &Route<'_>| {
        far.id
            .and_then(|id| groups.iter().position(|group| group.id == Some(id)))
    };
    let mut names: Vec<String> = Vec::with_capacity(groups.len());
    let mut shown: Vec<&Route<'_>> = Vec::with_capacity(groups.len());
    let mut taken = vec![false; bridges.len()];
    for (index, group) in groups.iter().enumerate() {
        let own = group
            .members
            .iter()
            .map(|&member| &owns[member])
            .find(|own| own.machine.is_reached());
        let through = || {
            (0..bridges.len()).find(|&bridge| {
                let far = &bridges[bridge];
                let is_this = match owner(far) {
                    Some(owner) => owner == index,
                    None => far.is(group.id, &group.names),
                };
                !taken[bridge] && far.machine.is_reached() && is_this
            })
        };
        let bridge = if own.is_some() { None } else { through() };
        let route = match (own, bridge) {
            (Some(own), _) => own,
            (None, Some(bridge)) => {
                taken[bridge] = true;
                &bridges[bridge]
            }
            (None, None) => &owns[group.members[0]],
        };
        names.push(group.names[0].to_owned());
        shown.push(route);
    }
    let watched_count = shown.len();
    assert_eq!(watched_count, groups.len());

    let mut firsts: Vec<&str> = Vec::new();
    for (bridge, far) in bridges.iter().enumerate() {
        let is_watched =
            owner(far).is_some() || groups.iter().any(|group| far.is(group.id, &group.names));
        if is_watched {
            continue;
        }
        assert!(!taken[bridge], "a bridge taken is a watched machine's");
        let only = watched_count..shown.len();
        let known = far
            .id
            .and_then(|id| only.clone().find(|&listed| shown[listed].id == Some(id)));
        let listed = known.or_else(|| {
            only.clone().find(|&listed| {
                let told = [
                    firsts[listed - watched_count],
                    shown[listed].machine.name.as_str(),
                ];
                far.is(shown[listed].id, &told)
            })
        });
        match listed {
            None => {
                let name = if names.contains(&far.machine.name) {
                    through(&far.machine)
                } else {
                    far.machine.name.clone()
                };
                names.push(name);
                shown.push(far);
                firsts.push(&far.machine.name);
            }
            Some(listed) => {
                if !shown[listed].machine.is_reached() && far.machine.is_reached() {
                    shown[listed] = far;
                }
            }
        }
    }
    assert_eq!(firsts.len(), shown.len() - watched_count);
    assert_eq!(names.len(), shown.len());
    let distinct: HashSet<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(distinct.len(), names.len(), "each machine is shown once");
    let routes: HashSet<&At> = shown.iter().map(|it| &it.machine.at).collect();
    assert_eq!(routes.len(), shown.len(), "each route reaches one machine");

    let visited = Visited::of(visits);
    let mut machines = Vec::with_capacity(shown.len());
    let mut inbox = Vec::new();
    let mut needs = Vec::new();
    let mut launch_warnings = Vec::new();
    let mut usage = Vec::new();
    for (name, route) in names.iter().zip(shown) {
        let machine = route.machine.clone().shown_as(name);
        machines.push(marks::read_machine(machine, &visited));
        let agents = route.agents.iter().map(|agent| agent.on_machine(name));
        inbox.extend(agents.map(|agent| marks::read_agent(agent, &visited)));
        needs.extend(route.needs.iter().map(|need| need.on_machine(name)));
        launch_warnings.extend(
            route
                .launch_warnings
                .iter()
                .map(|warning| warning.on_machine(name)),
        );
        usage.extend(
            route
                .usage
                .iter()
                .map(|(harness, reading)| (*harness, reading)),
        );
    }
    Model::assemble(machines, inbox, needs, launch_warnings, &usage)
}

#[cfg(test)]
mod tests {
    use crate::Explained;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::marks::Mark;
    use crate::model::Status;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn agent(machine: &str, name: &str, since: u64) -> Agent {
        Agent {
            machine: machine.to_owned(),
            pid: 1,
            started_at: None,
            terminal: None,
            harness: None,
            session_cost_micro_usd: None,
            name: name.to_owned(),
            flow_title: None,
            placed: None,
            status: Status::Busy,
            mark: Mark::Busy,
            since: Some(at(since)),
            seated: true,
        }
    }

    fn seated(at: &At, id: u64, reached: Reached, agents: &[(&str, u64)]) -> Seated {
        let name = at.on.clone().unwrap_or_else(|| at.via.clone());
        Seated {
            id: MachineId::of(id),
            agents: agents
                .iter()
                .map(|&(agent_name, since)| agent(&name, agent_name, since))
                .collect(),
            needs: Vec::new(),
            launch_warnings: Vec::new(),
            usage: Vec::new(),
            machine: Machine {
                name,
                at: at.clone(),
                reached,
                main_orchestrator: None,
                held: Held::Kept {
                    projects: Vec::new(),
                },
                tally: Tally::default(),
            },
        }
    }

    fn bridged(via: &str, on: &str) -> At {
        At {
            via: via.to_owned(),
            on: Some(on.to_owned()),
        }
    }

    type Rows<'a> = &'a [(Option<&'a str>, &'a str, u64)];

    fn told_by(luned: (&str, u64), far: &[(&str, u64, Reached)], agents: Rows<'_>) -> Arc<Telling> {
        let (luned, id) = luned;
        let on = |on: Option<&str>| -> Vec<(&str, u64)> {
            let run = agents.iter().filter(|(ran, _, _)| *ran == on);
            run.map(|&(_, name, since)| (name, since)).collect()
        };
        let own = seated(&At::luned(luned), id, Reached::Reached, &on(None));
        let bridged = far
            .iter()
            .map(|(far, id, reached)| {
                seated(&bridged(luned, far), *id, reached.clone(), &on(Some(far)))
            })
            .collect();
        Arc::new(Telling { own, bridged })
    }

    fn told(luned: &str, far: &[(&str, Reached)], agents: Rows<'_>) -> Arc<Telling> {
        let far: Vec<(&str, u64, Reached)> = far
            .iter()
            .map(|(far, reached)| (*far, 0, reached.clone()))
            .collect();
        told_by((luned, 0), &far, agents)
    }

    fn heard(luned: &str, telling: Arc<Telling>) -> Watched {
        Watched {
            luned: luned.to_owned(),
            reached: Reached::Reached,
            known: None,
            telling: Some(telling),
        }
    }

    fn lost(luned: &str, telling: Option<Arc<Telling>>) -> Watched {
        Watched {
            luned: luned.to_owned(),
            reached: unreached(),
            known: None,
            telling,
        }
    }

    fn reaching(luned: &str) -> Watched {
        Watched {
            luned: luned.to_owned(),
            reached: Reached::Reaching,
            known: None,
            telling: None,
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
            why: Explained::plain("luned is out of reach"),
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
        let model = gathered(
            &[heard("nixos", nixos), heard("mac", mac)],
            &Visits::default(),
        );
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
        let model = gathered(&watched, &Visits::default());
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
        let model = gathered(
            &[lost("nixos", Some(stale)), heard("mac", Arc::clone(&mac))],
            &Visits::default(),
        );
        assert_eq!(
            shown(&model),
            [
                ("nixos", &through, &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
            ]
        );
        assert_eq!(rows(&model), [("nixos", "fix")]);

        let neither = gathered(
            &[lost("nixos", None), lost("mac", Some(mac))],
            &Visits::default(),
        );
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
        let model = gathered(
            &[
                reaching("nixos.lan"),
                reaching("nixos.tail174781.ts.net"),
                heard("mac", mac),
            ],
            &Visits::default(),
        );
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
        let twice = gathered(
            &[
                reaching("nixos"),
                reaching("nixos.tail174781.ts.net"),
                heard("mac", mac),
            ],
            &Visits::default(),
        );
        let names: Vec<&str> = twice.machines.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["nixos", "nixos.tail174781.ts.net", "mac"]);
        assert_eq!(twice.machines[0].at, bridged("mac", "lorenzo@nixos"));
        assert_eq!(twice.machines[1].at, own);
    }

    #[test]
    fn a_machine_two_luneds_bridge_to_is_shown_once_through_one_that_reaches_it() {
        let unreached_far = Reached::Unreached {
            why: Explained::plain("ssh ended"),
            since: None,
        };
        let nixos = told("nixos", &[("me@vps", unreached_far.clone())], &[]);
        let mac = told(
            "mac",
            &[("vps.example.com", Reached::Reached)],
            &[(Some("vps.example.com"), "deploy", 7)],
        );
        let model = gathered(
            &[heard("nixos", Arc::clone(&nixos)), heard("mac", mac)],
            &Visits::default(),
        );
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
        let model = gathered(
            &[heard("nixos", nixos), heard("mac", down)],
            &Visits::default(),
        );
        assert_eq!(
            shown(&model)[2],
            ("me@vps", &bridged("nixos", "me@vps"), &unreached_far),
            "the machine keeps its name whichever luned shows it"
        );
    }

    #[test]
    fn a_machine_is_the_one_whose_id_its_luned_tells_whatever_each_calls_it() {
        let nixos = told_by(("nixos", 7), &[], &[(None, "fix", 40)]);
        let mac = told_by(
            ("mac", 3),
            &[
                ("lorenzo@100.64.0.7", 7, Reached::Reached),
                ("deploy@nixos.example.com", 9, Reached::Reached),
            ],
            &[
                (Some("lorenzo@100.64.0.7"), "fix", 40),
                (Some("deploy@nixos.example.com"), "deploy", 20),
            ],
        );
        let other = bridged("mac", "deploy@nixos.example.com");
        let both = vec![
            heard("nixos", Arc::clone(&nixos)),
            heard("mac", Arc::clone(&mac)),
        ];
        let model = gathered(&both, &Visits::default());
        assert_eq!(
            shown(&model),
            [
                ("nixos", &At::luned("nixos"), &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
                ("deploy@nixos.example.com", &other, &Reached::Reached),
            ],
            "an address is the machine of its id, and a like name of another id is not"
        );
        assert_eq!(
            rows(&model),
            [("nixos", "fix"), ("deploy@nixos.example.com", "deploy")]
        );

        let through = bridged("mac", "lorenzo@100.64.0.7");
        let last_told = vec![lost("nixos", Some(nixos)), heard("mac", Arc::clone(&mac))];
        let kept = Watched {
            known: Some(7),
            ..lost("nixos", None)
        };
        for watched in [last_told, vec![kept, heard("mac", Arc::clone(&mac))]] {
            let model = gathered(&watched, &Visits::default());
            assert_eq!(
                shown(&model),
                [
                    ("nixos", &through, &Reached::Reached),
                    ("mac", &At::luned("mac"), &Reached::Reached),
                    ("deploy@nixos.example.com", &other, &Reached::Reached),
                ]
            );
            assert_eq!(
                rows(&model),
                [("nixos", "fix"), ("deploy@nixos.example.com", "deploy")]
            );
        }

        let unknown = gathered(
            &[lost("nixos", None), heard("mac", mac)],
            &Visits::default(),
        );
        assert_eq!(
            shown(&unknown)[0],
            ("nixos", &other, &Reached::Reached),
            "with no id ever told, the name is all there is to go by"
        );
    }

    #[test]
    fn two_machines_of_one_name_are_two_machines_when_their_ids_differ() {
        let vps = told_by(("vps", 1), &[], &[(None, "ours", 30)]);
        let mac = told_by(
            ("mac", 3),
            &[("vps", 2, Reached::Reached)],
            &[(Some("vps"), "theirs", 20)],
        );
        let mini = told_by(
            ("mini", 4),
            &[("vps", 5, Reached::Reached), ("vps.lan", 2, unreached())],
            &[],
        );
        let model = gathered(
            &[heard("vps", vps), heard("mac", mac), heard("mini", mini)],
            &Visits::default(),
        );
        assert_eq!(
            shown(&model),
            [
                ("vps", &At::luned("vps"), &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reached),
                ("mini", &At::luned("mini"), &Reached::Reached),
                ("vps through mac", &bridged("mac", "vps"), &Reached::Reached),
                (
                    "vps through mini",
                    &bridged("mini", "vps"),
                    &Reached::Reached
                ),
            ]
        );
        assert_eq!(
            rows(&model),
            [("vps", "ours"), ("vps through mac", "theirs")]
        );
    }

    #[test]
    fn a_machine_listed_under_two_names_is_shown_once_by_the_one_that_reaches_it() {
        let by_name = told_by(("nixos", 7), &[], &[(None, "stale", 5)]);
        let by_address = told_by(("100.64.0.7", 7), &[], &[(None, "fix", 40)]);
        let model = gathered(
            &[
                lost("nixos", Some(by_name)),
                heard("100.64.0.7", Arc::clone(&by_address)),
                reaching("mac"),
            ],
            &Visits::default(),
        );
        assert_eq!(
            shown(&model),
            [
                ("nixos", &At::luned("100.64.0.7"), &Reached::Reached),
                ("mac", &At::luned("mac"), &Reached::Reaching),
            ]
        );
        assert_eq!(rows(&model), [("nixos", "fix")]);

        let first = gathered(
            &[heard("100.64.0.7", by_address), reaching("nixos")],
            &Visits::default(),
        );
        let names: Vec<&str> = first.machines.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(
            names,
            ["100.64.0.7", "nixos"],
            "a name with no id told is a machine of its own"
        );
    }

    #[test]
    fn two_names_are_one_machine_s_when_a_short_name_is_the_other_s_first_label() {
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
            assert!(same_name(one, other), "{one} is {other}");
            assert!(same_name(other, one), "{other} is {one}");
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
            assert!(!same_name(one, other), "{one} is not {other}");
            assert!(!same_name(other, one), "{other} is not {one}");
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
        assert_eq!(refused("a b"), "Machine names cannot contain spaces.");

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

    #[test]
    fn gathered_merges_and_renames_launch_warnings_from_watched_and_bridged_machines() {
        let mut own = seated(&At::luned("nixos"), 1, Reached::Reached, &[]);
        own.launch_warnings = vec![LaunchWarning {
            machine: "nixos".to_owned(),
            pid: 10,
            number: 1,
            text: "local mcp warning".to_owned(),
        }];
        let mut far = seated(&bridged("nixos", "lorenzo@mac"), 2, Reached::Reached, &[]);
        far.launch_warnings = vec![LaunchWarning {
            machine: "lorenzo@mac".to_owned(),
            pid: 20,
            number: 3,
            text: "remote mcp warning".to_owned(),
        }];
        let mut fallback = seated(&bridged("nixos", "lorenzo@vps"), 3, Reached::Reached, &[]);
        fallback.launch_warnings = vec![LaunchWarning {
            machine: "lorenzo@vps".to_owned(),
            pid: 30,
            number: 2,
            text: "bridged fallback warning".to_owned(),
        }];
        let nixos = heard(
            "nixos",
            Arc::new(Telling {
                own,
                bridged: vec![far, fallback],
            }),
        );
        let vps = Watched {
            luned: "vps".to_owned(),
            reached: unreached(),
            known: Some(3),
            telling: None,
        };
        let model = gathered(&[nixos, vps], &Visits::default());
        assert_eq!(
            model.launch_warnings,
            vec![
                LaunchWarning {
                    machine: "nixos".to_owned(),
                    pid: 10,
                    number: 1,
                    text: "local mcp warning".to_owned(),
                },
                LaunchWarning {
                    machine: "vps".to_owned(),
                    pid: 30,
                    number: 2,
                    text: "bridged fallback warning".to_owned(),
                },
                LaunchWarning {
                    machine: "lorenzo@mac".to_owned(),
                    pid: 20,
                    number: 3,
                    text: "remote mcp warning".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn matched_host_finds_exact_case_and_short_magicdns_equivalents() {
        let watched = vec!["desktop".to_owned(), "MacBook.tail1.ts.net".to_owned()];
        assert_eq!(
            matched_host("desktop.tail1.ts.net", &watched),
            Some("desktop".to_owned())
        );
        assert_eq!(
            matched_host("macbook.tail1.ts.net", &watched),
            Some("MacBook.tail1.ts.net".to_owned())
        );
        assert_eq!(
            matched_host("macbook", &watched),
            Some("MacBook.tail1.ts.net".to_owned())
        );
        assert_eq!(matched_host("other.tail1.ts.net", &watched), None);
        assert_eq!(matched_host("", &watched), None);
    }
}
