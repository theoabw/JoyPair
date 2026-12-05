//! Explicitly opted-in pairing removal and automatic pairing.
//!
//! Removal is immediate: a paired Joy-Con that Windows reports as disconnected
//! loses its pairing on the first observation, without a grace period. Automatic
//! pairing covers both controllers whose pairing was removed and, when enabled,
//! any unpaired Joy-Con that appears in pairing mode.

use super::{AutoRepairPhase, Device, HidStatus, Side, joycon_side};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// A failed automatic step is not retried for the same controller until this
/// delay has passed. Successful steps clear the marker immediately.
const RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub device: Device,
    pub address: Option<String>,
    /// Informational: Classic SYNC-mode endpoints may omit this property.
    pub present: Option<bool>,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CandidateDecision {
    pub id: String,
    pub can_pair: bool,
    pub address: Option<String>,
    pub present: Option<bool>,
    pub accepted: bool,
    pub reason: &'static str,
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(super) struct SyncRefresh {
    last: Option<Instant>,
}
#[cfg_attr(not(windows), allow(dead_code))]
impl SyncRefresh {
    pub(super) fn new() -> Self {
        Self { last: None }
    }
    /// `idle` is false while the AEP watcher is still enumerating, so a
    /// refresh cannot abort an inquiry before it has a chance to find SYNC mode.
    pub(super) fn due(
        &mut self,
        waiting: bool,
        radio_on: bool,
        busy: bool,
        idle: bool,
        now: Instant,
    ) -> bool {
        if !waiting || !radio_on {
            self.last = None;
            return false;
        }
        if busy {
            return false;
        }
        if !idle {
            // Restarting mid-enumeration only throws away the inquiry in flight.
            // Start the quiet interval when the scan ends, not when it began.
            self.last = Some(now);
            return false;
        }
        if self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(2))
        {
            self.last = Some(now);
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Remove,
    Pair,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token {
    generation: u64,
    step: Step,
}

pub(super) struct Request {
    pub id: String,
    pub token: Token,
}

#[derive(Clone)]
struct Target {
    id: String,
    side: Side,
    address: Option<String>,
}

impl Target {
    fn of(observation: &Observation) -> Self {
        Self {
            id: observation.device.id.clone(),
            side: observation.device.side,
            address: effective_address(observation),
        }
    }
}

pub(super) struct AutoRepair {
    /// Remove the Windows pairing when a paired, disconnected Joy-Con is seen.
    unpair_enabled: bool,
    /// Pair any unpaired Joy-Con that appears in pairing mode.
    auto_pair_any: bool,
    phase: AutoRepairPhase,
    generation: u64,
    remove_attempts: BTreeMap<String, Instant>,
    pair_attempts: BTreeMap<String, Instant>,
    target: Option<Target>,
    /// Controllers whose pairing was removed and that are expected back in
    /// SYNC mode. Kept so the UI can guide the user even when other devices
    /// are still being unpaired.
    pending_sync: Vec<Target>,
    /// Controllers that were just paired. They are not removed again until
    /// Windows reports a live link, because pairing and live evidence are
    /// separate states and a freshly paired controller may look disconnected
    /// for a moment.
    awaiting_live: Vec<Target>,
}

impl AutoRepair {
    pub(super) fn new() -> Self {
        Self {
            unpair_enabled: false,
            auto_pair_any: false,
            phase: AutoRepairPhase::Off,
            generation: 0,
            remove_attempts: BTreeMap::new(),
            pair_attempts: BTreeMap::new(),
            target: None,
            pending_sync: Vec::new(),
            awaiting_live: Vec::new(),
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.unpair_enabled
    }
    pub(super) fn auto_pair_any(&self) -> bool {
        self.auto_pair_any
    }
    pub(super) fn active(&self) -> bool {
        self.unpair_enabled || self.auto_pair_any
    }
    pub(super) fn phase(&self) -> &AutoRepairPhase {
        &self.phase
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        if self.unpair_enabled == enabled {
            return;
        }
        self.unpair_enabled = enabled;
        self.remove_attempts.clear();
        self.reset_cycle();
    }

    pub(super) fn set_auto_pair_any(&mut self, enabled: bool) {
        if self.auto_pair_any == enabled {
            return;
        }
        self.auto_pair_any = enabled;
        self.pair_attempts.clear();
        self.reset_cycle();
    }

    /// A manual action supersedes the automatic cycle but not its opt-in.
    pub(super) fn reset_cycle(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.target = None;
        self.pending_sync.clear();
        self.remove_attempts.clear();
        self.pair_attempts.clear();
        self.phase = if self.active() {
            AutoRepairPhase::Armed
        } else {
            AutoRepairPhase::Off
        };
    }

    /// Keep a manually paired controller from being removed again before
    /// Windows reports the link that the pairing just created.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn protect(&mut self, id: &str, observations: &[Observation]) {
        let Some(observation) = observations.iter().find(|o| o.device.id == id) else {
            return;
        };
        if !self.awaiting_live.iter().any(|target| target.id == id) {
            self.awaiting_live.push(Target::of(observation));
        }
    }

    pub(super) fn token_step(token: Token) -> Step {
        token.step
    }
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn is_current(&self, token: Token) -> bool {
        self.active() && token.generation == self.generation
    }
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn pair_candidate_is_current(
        &self,
        token: Token,
        observations: &[Observation],
        id: &str,
    ) -> bool {
        if !self.is_current(token) || token.step != Step::Pair {
            return false;
        }
        let Some(target) = &self.target else {
            return false;
        };
        select_candidate(target, observations).is_some_and(|candidate| candidate.device.id == id)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn candidate_decisions(
        &self,
        observations: &[Observation],
    ) -> Vec<CandidateDecision> {
        let Some(target) = self.target.as_ref().or_else(|| self.pending_sync.first()) else {
            return Vec::new();
        };
        let side_count = observations
            .iter()
            .filter(|o| base_candidate(target, o))
            .count();
        let chosen = select_candidate(target, observations);
        observations
            .iter()
            .map(|o| {
                let reason = candidate_reason(target, o, side_count);
                let accepted = chosen.is_some_and(|candidate| candidate.device.id == o.device.id);
                CandidateDecision {
                    id: o.device.id.clone(),
                    can_pair: o.device.can_pair,
                    address: effective_address(o),
                    present: o.present,
                    accepted,
                    reason: if reason == "eligible" && !accepted {
                        "ambiguous_matching_candidates"
                    } else {
                        reason
                    },
                }
            })
            .collect()
    }

    pub(super) fn complete(&mut self, token: Token, success: bool) {
        // Disabling or superseding a cycle doesn't cancel Windows. Its late
        // completion must not re-arm a new automatic mutation or restore a target.
        if !self.active() || token.generation != self.generation {
            return;
        }
        let target = self.target.take();
        if success && let Some(target) = target {
            match token.step {
                Step::Remove => {
                    if !self
                        .pending_sync
                        .iter()
                        .any(|pending| pending.id == target.id)
                    {
                        self.phase = AutoRepairPhase::WaitingForSync { side: target.side };
                        self.pending_sync.push(target);
                    }
                }
                Step::Pair => {
                    self.pair_attempts.remove(&target.id);
                    self.pending_sync
                        .retain(|pending| !same_controller(pending, &target));
                    if !self.awaiting_live.iter().any(|live| live.id == target.id) {
                        self.awaiting_live.push(target);
                    }
                }
            }
        }
        self.phase = match self.pending_sync.first() {
            Some(target) => AutoRepairPhase::WaitingForSync { side: target.side },
            None if self.active() => AutoRepairPhase::Armed,
            None => AutoRepairPhase::Off,
        };
    }

    /// True while discovery should keep refreshing for a SYNC-mode appearance.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn wants_sync_polling(&self) -> bool {
        self.active() && (self.auto_pair_any || !self.pending_sync.is_empty())
    }

    pub(super) fn next(
        &mut self,
        observations: &[Observation],
        radio_on: bool,
        busy: bool,
        now: Instant,
    ) -> Option<Request> {
        if !self.active() {
            return None;
        }
        if !radio_on {
            // Power-off and unknown periods never count as a disconnect.
            return None;
        }
        if busy || self.target.is_some() {
            return None;
        }
        self.prune(observations);

        if self.unpair_enabled {
            for observation in observations {
                let device = &observation.device;
                if !is_joycon(device) || !device.paired || !disconnected(device) {
                    continue;
                }
                if self
                    .awaiting_live
                    .iter()
                    .any(|target| target_matches(target, observation))
                {
                    continue;
                }
                if retry_pending(&self.remove_attempts, &device.id, now) {
                    continue;
                }
                self.remove_attempts.insert(device.id.clone(), now);
                self.phase = AutoRepairPhase::Unpairing {
                    name: device.name.clone(),
                };
                self.target = Some(Target::of(observation));
                return Some(Request {
                    id: device.id.clone(),
                    token: Token {
                        generation: self.generation,
                        step: Step::Remove,
                    },
                });
            }
        }

        let observation = self.pair_candidate(observations, now)?;
        let device = &observation.device;
        self.pair_attempts.insert(device.id.clone(), now);
        self.phase = AutoRepairPhase::Pairing {
            name: device.name.clone(),
        };
        self.target = Some(Target::of(observation));
        Some(Request {
            id: device.id.clone(),
            token: Token {
                generation: self.generation,
                step: Step::Pair,
            },
        })
    }

    fn pair_candidate<'a>(
        &self,
        observations: &'a [Observation],
        now: Instant,
    ) -> Option<&'a Observation> {
        for target in &self.pending_sync {
            let Some(observation) = select_candidate(target, observations) else {
                continue;
            };
            if !retry_pending(&self.pair_attempts, &observation.device.id, now) {
                return Some(observation);
            }
        }
        if !self.auto_pair_any {
            return None;
        }
        select_any_candidate(observations, &self.pair_attempts, now)
    }

    /// Forget per-device attempt markers once the device state makes them
    /// irrelevant, and drop live observations from the post-pairing hold.
    fn prune(&mut self, observations: &[Observation]) {
        for observation in observations {
            let device = &observation.device;
            if live(device) {
                self.remove_attempts.remove(&device.id);
                self.pair_attempts.remove(&device.id);
                self.awaiting_live.retain(|target| target.id != device.id);
            } else if device.paired {
                self.pair_attempts.remove(&device.id);
            } else {
                self.remove_attempts.remove(&device.id);
            }
        }
        self.remove_attempts
            .retain(|id, _| observations.iter().any(|o| &o.device.id == id));
        self.pair_attempts
            .retain(|id, _| observations.iter().any(|o| &o.device.id == id));
        self.awaiting_live.retain(|target| {
            observations
                .iter()
                .any(|o| o.device.id == target.id && !live(&o.device))
        });
    }
}

fn retry_pending(attempts: &BTreeMap<String, Instant>, id: &str, now: Instant) -> bool {
    attempts
        .get(id)
        .is_some_and(|attempt| now.saturating_duration_since(*attempt) < RETRY)
}

fn effective_address(observation: &Observation) -> Option<String> {
    observation
        .address
        .clone()
        .or_else(|| super::address_from_id(&observation.device.id))
}

fn base_candidate(target: &Target, observation: &Observation) -> bool {
    is_joycon(&observation.device)
        && target.side == observation.device.side
        && !observation.device.paired
        && observation.device.can_pair
}

fn candidate_reason(target: &Target, observation: &Observation, side_count: usize) -> &'static str {
    if !is_joycon(&observation.device) {
        return "not_joycon";
    }
    if target.side != observation.device.side {
        return "wrong_side";
    }
    if observation.device.paired {
        return "already_paired";
    }
    if !observation.device.can_pair {
        return "cannot_pair";
    }
    match (target.address.as_ref(), effective_address(observation)) {
        (Some(expected), Some(actual)) if expected != &actual => "address_mismatch",
        (None, _) | (_, None) if side_count != 1 => "ambiguous_missing_address",
        _ => "eligible",
    }
}

fn select_candidate<'a>(
    target: &Target,
    observations: &'a [Observation],
) -> Option<&'a Observation> {
    let side_count = observations
        .iter()
        .filter(|o| base_candidate(target, o))
        .count();
    let mut matches = observations
        .iter()
        .filter(|o| candidate_reason(target, o, side_count) == "eligible");
    let first = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(first)
    }
}

/// Pick one unpaired Joy-Con in pairing mode without an address expectation.
/// A side with more than one candidate is ambiguous and is skipped.
fn select_any_candidate<'a>(
    observations: &'a [Observation],
    attempts: &BTreeMap<String, Instant>,
    now: Instant,
) -> Option<&'a Observation> {
    for side in [Side::Right, Side::Left] {
        let mut matches = observations.iter().filter(|o| {
            is_joycon(&o.device)
                && o.device.side == side
                && !o.device.paired
                && o.device.can_pair
                && o.present != Some(false)
                && !retry_pending(attempts, &o.device.id, now)
        });
        let Some(first) = matches.next() else {
            continue;
        };
        if matches.next().is_none() {
            return Some(first);
        }
    }
    None
}

fn same_controller(left: &Target, right: &Target) -> bool {
    left.id == right.id
        || (left.side == right.side
            && left
                .address
                .as_ref()
                .zip(right.address.as_ref())
                .is_some_and(|(left, right)| left == right))
}

fn target_matches(target: &Target, observation: &Observation) -> bool {
    if target.id == observation.device.id {
        return true;
    }
    target.side == observation.device.side
        && target
            .address
            .as_ref()
            .is_some_and(|address| effective_address(observation).as_ref() == Some(address))
}

fn is_joycon(device: &Device) -> bool {
    joycon_side(&device.name) == Some(device.side)
}
fn live(device: &Device) -> bool {
    device.bluetooth_connected == Some(true) || device.hid_status == HidStatus::Available
}
pub(super) fn disconnected(device: &Device) -> bool {
    device.bluetooth_connected == Some(false) && device.hid_status != HidStatus::Available
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(id: &str) -> Observation {
        Observation {
            device: Device {
                id: id.into(),
                name: "Joy-Con (L)".into(),
                side: Side::Left,
                paired: true,
                can_pair: false,
                bluetooth_connected: Some(false),
                hid_status: HidStatus::Unavailable,
            },
            address: Some("AABBCCDDEEFF".into()),
            present: None,
        }
    }

    fn candidate(id: &str) -> Observation {
        let mut observation = observation(id);
        observation.device.paired = false;
        observation.device.can_pair = true;
        observation.address = Some("001122334455".into());
        observation
    }

    fn armed() -> AutoRepair {
        let mut state = AutoRepair::new();
        state.set_enabled(true);
        state
    }

    fn remove(state: &mut AutoRepair, now: Instant) -> Request {
        state
            .next(&[observation("a")], true, false, now)
            .expect("removal is immediate")
    }

    #[test]
    fn settings_expose_their_own_state() {
        let mut state = AutoRepair::new();
        assert!(!state.enabled());
        assert!(!state.auto_pair_any());
        state.set_enabled(true);
        assert!(state.enabled());
        assert!(!state.auto_pair_any());
        state.set_auto_pair_any(true);
        assert!(state.auto_pair_any());
    }

    #[test]
    fn removal_is_immediate_even_at_startup() {
        let now = Instant::now();
        let mut state = armed();
        assert_eq!(
            state
                .next(&[observation("a")], true, false, now)
                .expect("eligible now")
                .id,
            "a"
        );
        assert_eq!(
            state.phase(),
            &AutoRepairPhase::Unpairing {
                name: "Joy-Con (L)".into()
            }
        );
    }

    #[test]
    fn missing_unknown_or_live_evidence_is_never_a_disconnect() {
        let now = Instant::now();
        for mutate in [0, 1, 2] {
            let mut state = armed();
            let mut observation = observation("a");
            match mutate {
                0 => observation.device.bluetooth_connected = None,
                1 => observation.device.bluetooth_connected = Some(true),
                _ => observation.device.hid_status = HidStatus::Available,
            }
            assert!(state.next(&[observation], true, false, now).is_none());
        }
    }

    #[test]
    fn both_controllers_are_unpaired_without_waiting_for_the_first_to_return() {
        let now = Instant::now();
        let mut state = armed();
        let mut right = observation("b");
        right.device.name = "Joy-Con (R)".into();
        right.device.side = Side::Right;
        let first = state
            .next(&[observation("a"), right.clone()], true, false, now)
            .expect("first removal");
        state.complete(first.token, true);
        assert_eq!(
            state.phase(),
            &AutoRepairPhase::WaitingForSync { side: Side::Left }
        );
        let second = state
            .next(&[observation("a"), right], true, false, now)
            .expect("second removal is not blocked by the first controller");
        assert_eq!(second.id, "b");
        state.complete(second.token, true);
        assert_eq!(state.pending_sync.len(), 2);
    }

    #[test]
    fn removed_controller_is_paired_when_the_same_address_appears() {
        let now = Instant::now();
        let mut state = armed();
        let request = remove(&mut state, now);
        state.complete(request.token, true);
        let mut appeared = candidate("new");
        appeared.address = Some("AABBCCDDEEFF".into());
        appeared.present = Some(true);
        let pair = state
            .next(std::slice::from_ref(&appeared), true, false, now)
            .expect("pair matching controller");
        assert_eq!(AutoRepair::token_step(pair.token), Step::Pair);
        assert!(state.pair_candidate_is_current(
            pair.token,
            std::slice::from_ref(&appeared),
            "new"
        ));
        state.complete(pair.token, true);
        assert!(state.pending_sync.is_empty());
        assert_eq!(state.phase(), &AutoRepairPhase::Armed);
        assert!(state.awaiting_live.iter().any(|target| target.id == "new"));
    }

    #[test]
    fn mismatched_address_is_not_the_removed_controller() {
        let now = Instant::now();
        let mut state = armed();
        let request = remove(&mut state, now);
        state.complete(request.token, true);
        let mut appeared = candidate("new");
        appeared.address = Some("001122334455".into());
        assert!(
            state
                .next(std::slice::from_ref(&appeared), true, false, now)
                .is_none()
        );
    }

    #[test]
    fn failed_removal_retries_only_after_the_delay() {
        let now = Instant::now();
        let mut state = armed();
        let request = remove(&mut state, now);
        state.complete(request.token, false);
        assert!(
            state
                .next(
                    &[observation("a")],
                    true,
                    false,
                    now + Duration::from_secs(1)
                )
                .is_none()
        );
        assert!(
            state
                .next(&[observation("a")], true, false, now + RETRY)
                .is_some()
        );
    }

    #[test]
    fn auto_pair_any_pairs_an_unpaired_controller_without_a_previous_removal() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        state.set_auto_pair_any(true);
        let request = state
            .next(&[candidate("new")], true, false, now)
            .expect("pair any discovered controller");
        assert_eq!(AutoRepair::token_step(request.token), Step::Pair);
        state.complete(request.token, true);
        assert_eq!(state.phase(), &AutoRepairPhase::Armed);
    }

    #[test]
    fn auto_pair_any_never_touches_paired_or_non_joycon_devices() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        state.set_auto_pair_any(true);
        let mut other = candidate("other");
        other.device.name = "Pro Controller".into();
        let mut unpairable = candidate("unpairable");
        unpairable.device.can_pair = false;
        assert!(
            state
                .next(
                    &[observation("paired"), other, unpairable],
                    true,
                    false,
                    now
                )
                .is_none()
        );
    }

    #[test]
    fn auto_pair_any_skips_an_ambiguous_side() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        state.set_auto_pair_any(true);
        let mut second = candidate("new2");
        second.address = Some("112233445566".into());
        assert!(
            state
                .next(&[candidate("new1"), second], true, false, now)
                .is_none()
        );
    }

    #[test]
    fn auto_pair_any_picks_the_other_side_deterministically() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        state.set_auto_pair_any(true);
        let mut left = candidate("left");
        left.address = Some("112233445566".into());
        let mut right = candidate("right");
        right.device.name = "Joy-Con (R)".into();
        right.device.side = Side::Right;
        right.address = Some("334455667788".into());
        let request = state
            .next(&[left, right], true, false, now)
            .expect("one candidate per side");
        assert_eq!(request.id, "right");
    }

    #[test]
    fn failed_auto_pair_retries_only_after_the_delay() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        state.set_auto_pair_any(true);
        let request = state
            .next(&[candidate("new")], true, false, now)
            .expect("pair");
        state.complete(request.token, false);
        assert!(
            state
                .next(
                    &[candidate("new")],
                    true,
                    false,
                    now + Duration::from_secs(1)
                )
                .is_none()
        );
        assert!(
            state
                .next(&[candidate("new")], true, false, now + RETRY)
                .is_some()
        );
    }

    #[test]
    fn a_freshly_paired_controller_is_not_removed_until_it_reports_a_link() {
        let now = Instant::now();
        let mut state = armed();
        state.protect("new", &[candidate("new")]);
        let mut still_disconnected = observation("new");
        still_disconnected.device.paired = true;
        assert!(
            state
                .next(
                    &[still_disconnected.clone()],
                    true,
                    false,
                    now + Duration::from_secs(100)
                )
                .is_none()
        );
        let mut live = still_disconnected;
        live.device.bluetooth_connected = Some(true);
        state.next(&[live], true, false, now + Duration::from_secs(101));
        assert!(
            state
                .next(
                    &[observation("new")],
                    true,
                    false,
                    now + Duration::from_secs(102)
                )
                .is_some()
        );
    }

    #[test]
    fn radio_off_and_busy_never_start_an_operation() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        state.set_enabled(true);
        state.set_auto_pair_any(true);
        assert!(state.next(&[candidate("new")], false, false, now).is_none());
        assert!(state.next(&[candidate("new")], true, true, now).is_none());
    }

    #[test]
    fn disabling_ignores_late_completion() {
        let now = Instant::now();
        let mut state = armed();
        let request = remove(&mut state, now);
        state.set_enabled(false);
        state.complete(request.token, true);
        assert_eq!(state.phase(), &AutoRepairPhase::Off);
        assert!(state.pending_sync.is_empty());
    }

    #[test]
    fn manual_actions_clear_the_automatic_cycle() {
        let now = Instant::now();
        let mut state = armed();
        let request = remove(&mut state, now);
        state.complete(request.token, true);
        assert!(!state.pending_sync.is_empty());
        state.reset_cycle();
        assert!(state.pending_sync.is_empty());
        assert_eq!(state.phase(), &AutoRepairPhase::Armed);
    }

    #[test]
    fn sync_polling_covers_auto_pair_any_and_pending_sync_targets() {
        let now = Instant::now();
        let mut state = AutoRepair::new();
        assert!(!state.wants_sync_polling());
        state.set_auto_pair_any(true);
        assert!(state.wants_sync_polling());
        state.set_auto_pair_any(false);
        assert!(!state.wants_sync_polling());
        state.set_enabled(true);
        let request = state.next(&[observation("a")], true, false, now).unwrap();
        state.complete(request.token, true);
        assert!(state.wants_sync_polling());
    }

    #[test]
    fn sync_refresh_is_immediate_bounded_and_stops_when_inactive() {
        let now = Instant::now();
        let mut refresh = SyncRefresh::new();
        assert!(!refresh.due(false, true, false, true, now));
        assert!(!refresh.due(true, true, true, true, now));
        assert!(refresh.due(true, true, false, true, now));
        assert!(!refresh.due(true, true, false, true, now + Duration::from_secs(1)));
        assert!(!refresh.due(true, true, false, false, now + Duration::from_secs(2)));
        assert!(!refresh.due(true, true, false, true, now + Duration::from_secs(3)));
        assert!(refresh.due(true, true, false, true, now + Duration::from_secs(4)));
        assert!(!refresh.due(true, false, false, true, now + Duration::from_secs(5)));
        assert!(refresh.due(true, true, false, true, now + Duration::from_secs(5)));
    }

    #[test]
    fn candidate_decisions_explain_rejections() {
        let now = Instant::now();
        let mut state = armed();
        let request = remove(&mut state, now);
        state.complete(request.token, true);
        let mut wrong_address = candidate("wrong");
        wrong_address.address = Some("112233445566".into());
        let mut paired = candidate("paired");
        paired.device.paired = true;
        let mut matching = candidate("new");
        matching.address = Some("AABBCCDDEEFF".into());
        let decisions = state.candidate_decisions(&[matching, wrong_address, paired]);
        let reason = |id: &str| {
            decisions
                .iter()
                .find(|decision| decision.id == id)
                .map(|decision| decision.reason)
        };
        assert_eq!(reason("new"), Some("eligible"));
        assert_eq!(reason("wrong"), Some("address_mismatch"));
        assert_eq!(reason("paired"), Some("already_paired"));
    }
}
