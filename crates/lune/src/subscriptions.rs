use std::time::SystemTime;

use lune_protocol::telemetry::{self, AgentUsage, USAGE_WINDOWS_MAX, UsageWindow};

use crate::agents::Harness;

const HARNESSES_MAX: usize = Harness::ALL.len();

const _: () = assert!(HARNESSES_MAX > 0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subscription {
    harness: Harness,
    windows: Vec<UsageWindow>,
}

impl Subscription {
    #[must_use]
    pub fn of_agents<'a>(
        harness: Harness,
        usages: impl IntoIterator<Item = &'a AgentUsage>,
        wall: SystemTime,
    ) -> Option<Self> {
        Self::running(harness, telemetry::freshest_windows(usages), wall)
    }

    fn still_running_dated(&self, wall: SystemTime) -> Option<Self> {
        let dated = self
            .windows
            .iter()
            .filter(|window| window.resets_at.is_some())
            .cloned()
            .collect();
        Self::running(self.harness, dated, wall)
    }

    fn running(harness: Harness, mut windows: Vec<UsageWindow>, wall: SystemTime) -> Option<Self> {
        windows.retain(|window| window.resets_at.is_none_or(|at| at > wall));
        windows.truncate(USAGE_WINDOWS_MAX);
        if windows.is_empty() {
            return None;
        }
        assert!(windows.len() <= USAGE_WINDOWS_MAX);
        Some(Self { harness, windows })
    }

    #[must_use]
    pub const fn harness(&self) -> Harness {
        self.harness
    }

    #[must_use]
    pub fn windows(&self) -> &[UsageWindow] {
        assert_ne!(self.windows.len(), 0);
        &self.windows
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    subscriptions: Vec<Subscription>,
}

impl Heard {
    pub fn hear(&mut self, heard: impl IntoIterator<Item = Subscription>) {
        for subscription in heard {
            match self
                .subscriptions
                .iter_mut()
                .find(|known| known.harness == subscription.harness)
            {
                Some(known) => *known = subscription,
                None => self.subscriptions.push(subscription),
            }
        }
        assert!(self.subscriptions.len() <= HARNESSES_MAX);
    }

    #[must_use]
    pub fn running(&self, harness: Harness, wall: SystemTime) -> Option<Subscription> {
        self.subscriptions
            .iter()
            .find(|known| known.harness == harness)
            .and_then(|known| known.still_running_dated(wall))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lune_protocol::telemetry::{TelemetryText, UsedPermille};

    use super::*;

    fn window(label: &str, used: u16, resets_at: Option<SystemTime>) -> UsageWindow {
        UsageWindow {
            label: TelemetryText::parse(label).unwrap(),
            used_permille: UsedPermille::try_new(used).unwrap(),
            resets_at,
        }
    }

    #[test]
    fn a_subscription_is_the_freshest_running_windows_of_its_agents() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let week = Some(wall + Duration::from_hours(50));
        let idle = AgentUsage::new(
            vec![window("5h", 100, Some(wall)), window("7d", 300, week)],
            Some(420_000),
        )
        .unwrap();
        let busy = AgentUsage::new(vec![window("7d", 400, week)], None).unwrap();

        let subscription =
            Subscription::of_agents(Harness::ClaudeCode, [&idle, &busy], wall).unwrap();
        assert_eq!(subscription.harness(), Harness::ClaudeCode);
        assert_eq!(subscription.windows(), [window("7d", 400, week)]);

        let reset = AgentUsage::new(vec![window("5h", 100, Some(wall))], None).unwrap();
        assert_eq!(
            Subscription::of_agents(Harness::Codex, [&reset], wall),
            None
        );
        let cost_only = AgentUsage::new(Vec::new(), Some(260_000)).unwrap();
        assert_eq!(
            Subscription::of_agents(Harness::Pi, [&cost_only], wall),
            None
        );
    }

    #[test]
    fn what_was_heard_is_kept_for_each_harness_until_its_windows_reset() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let soon = Some(wall + Duration::from_mins(30));
        let usage = |used| AgentUsage::new(vec![window("5h", used, soon)], None).unwrap();
        let of = |harness, used| Subscription::of_agents(harness, [&usage(used)], wall).unwrap();

        let mut heard = Heard::default();
        heard.hear([of(Harness::ClaudeCode, 100), of(Harness::Codex, 200)]);
        heard.hear([of(Harness::ClaudeCode, 150)]);

        assert_eq!(
            heard.running(Harness::ClaudeCode, wall),
            Some(of(Harness::ClaudeCode, 150))
        );
        assert_eq!(
            heard.running(Harness::Codex, wall),
            Some(of(Harness::Codex, 200))
        );
        assert_eq!(heard.running(Harness::Antigravity, wall), None);
        let after = wall + Duration::from_mins(30);
        assert_eq!(heard.running(Harness::ClaudeCode, after), None);
    }

    #[test]
    fn a_window_with_no_reset_is_not_kept_once_its_agents_have_gone() {
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_007);
        let soon = Some(wall + Duration::from_mins(30));
        let mixed =
            AgentUsage::new(vec![window("5h", 100, None), window("7d", 300, soon)], None).unwrap();
        let undated = AgentUsage::new(vec![window("5h", 900, None)], None).unwrap();

        let mut heard = Heard::default();
        heard.hear([
            Subscription::of_agents(Harness::Antigravity, [&mixed], wall).unwrap(),
            Subscription::of_agents(Harness::Codex, [&undated], wall).unwrap(),
        ]);

        let kept = heard.running(Harness::Antigravity, wall).unwrap();
        assert_eq!(kept.windows(), [window("7d", 300, soon)]);
        assert_eq!(
            heard.running(Harness::Codex, wall),
            None,
            "a window that never resets would otherwise stay on the bar for good"
        );
    }
}
