//! Read-only radio observation. This module never requests access or sets state.

use super::{AdapterState, aggregate_adapter_states};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Foundation::TypedEventHandler;
use windows::core::{IInspectable, Result};
use windows_collections::IVectorView;
use windows_future::{AsyncStatus, IAsyncOperation};

const ENUMERATION_TIMEOUT: Duration = Duration::from_secs(10);

struct Registration {
    radio: Radio,
    token: i64,
}
impl Drop for Registration {
    fn drop(&mut self) {
        let _ = self.radio.RemoveStateChanged(self.token);
    }
}

struct Query {
    operation: IAsyncOperation<IVectorView<Radio>>,
    deadline: Instant,
    cancelled: bool,
}

/// All COM operations run on the Bluetooth worker's initialized MTA thread.
pub(super) struct RadioMonitor {
    state: AdapterState,
    query: Option<Query>,
    registrations: Vec<Registration>,
    notifications: Sender<u64>,
    changes: Receiver<u64>,
    generation: u64,
    retry_after_completion: bool,
}

impl RadioMonitor {
    pub(super) fn new() -> Self {
        let (notifications, changes) = mpsc::channel();
        Self {
            state: AdapterState::Checking,
            query: None,
            registrations: Vec::new(),
            notifications,
            changes,
            generation: 0,
            retry_after_completion: false,
        }
    }

    pub(super) fn state(&self) -> &AdapterState {
        &self.state
    }

    pub(super) fn preflight_state(&self) -> AdapterState {
        if self.state.allows_mutation() {
            self.observed_states()
        } else {
            self.state.clone()
        }
    }

    pub(super) fn has_pending_query(&self) -> bool {
        self.query.is_some()
    }

    pub(super) fn shutdown(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.registrations.clear();
        self.retry_after_completion = false;
        if let Some(query) = &mut self.query {
            let _ = query.operation.Cancel();
            query.cancelled = true;
        }
    }

    pub(super) fn refresh(&mut self) {
        if let Some(query) = &self.query {
            // Don't accumulate abandoned OS operations when Scan is clicked.
            // A timed-out operation must actually terminate before a retry.
            self.retry_after_completion |= query.cancelled;
            return;
        }
        self.state = AdapterState::Checking;
        match Radio::GetRadiosAsync() {
            Ok(operation) => {
                self.query = Some(Query {
                    operation,
                    deadline: Instant::now() + ENUMERATION_TIMEOUT,
                    cancelled: false,
                });
            }
            Err(error) => {
                self.state =
                    AdapterState::Unknown(format!("Couldn't enumerate Bluetooth radios: {error}"));
                tracing::warn!(error = %error, "Bluetooth radio enumeration couldn't start");
            }
        }
    }

    /// Pumps async completion and queued StateChanged notifications, not radio
    /// enumeration or periodic hardware-state reads. Returns true on state change.
    pub(super) fn poll(&mut self) -> bool {
        let previous = self.state.clone();
        if let Some(mut query) = self.query.take() {
            match query.operation.Status() {
                Ok(AsyncStatus::Started) => {
                    if !query.cancelled && Instant::now() >= query.deadline {
                        query.cancelled = true;
                        let cancellation = query.operation.Cancel();
                        self.state = AdapterState::Unknown(match cancellation {
                            Ok(()) => "Bluetooth radio enumeration timed out. Cancellation requested; waiting for Windows completion. Scan can retry after completion.".into(),
                            Err(error) => format!("Bluetooth radio enumeration timed out. Cancellation failed: {error}. Waiting for Windows completion."),
                        });
                        tracing::warn!(state = %self.state, "Bluetooth radio enumeration timed out");
                    }
                    self.query = Some(query);
                }
                Ok(_) => {
                    if query.cancelled {
                        // Never replace current evidence with the stale result of
                        // a query whose timeout has already been reported.
                        let _ = query.operation.GetResults();
                        if self.retry_after_completion {
                            self.retry_after_completion = false;
                            self.refresh();
                        }
                    } else {
                        match query
                            .operation
                            .GetResults()
                            .and_then(|radios| self.install(radios))
                        {
                            Ok(()) => {}
                            Err(error) => {
                                self.generation = self.generation.wrapping_add(1);
                                self.registrations.clear();
                                self.state = AdapterState::Unknown(format!(
                                    "Couldn't read Bluetooth radios: {error}"
                                ));
                                tracing::warn!(error = %error, "Bluetooth radio enumeration failed");
                            }
                        }
                    }
                }
                Err(error) => {
                    if !query.cancelled {
                        query.cancelled = true;
                        let _ = query.operation.Cancel();
                        self.state = AdapterState::Unknown(format!(
                            "Couldn't inspect pending Bluetooth radio enumeration: {error}. Cancellation requested."
                        ));
                        tracing::warn!(error = %error, "Bluetooth radio enumeration status failed");
                    }
                    // Status failure is not evidence of actual completion.
                    self.query = Some(query);
                }
            }
        }
        let mut changed = false;
        for generation in self.changes.try_iter() {
            if generation == self.generation {
                changed = true;
            }
        }
        if changed && self.query.is_none() {
            self.read_states();
        }
        if previous != self.state {
            tracing::info!(state = %self.state, "Bluetooth radio state changed");
            true
        } else {
            false
        }
    }

    fn install(&mut self, radios: IVectorView<Radio>) -> Result<()> {
        self.generation = self.generation.wrapping_add(1);
        self.registrations.clear();
        // Index explicitly. The generated IntoIterator implementation may unwrap
        // COM failures, which must not panic on a driver or access error.
        for index in 0..radios.Size()? {
            let radio = radios.GetAt(index)?;
            if radio.Kind()? != RadioKind::Bluetooth {
                continue;
            }
            let notifications = self.notifications.clone();
            let generation = self.generation;
            let token = radio.StateChanged(&TypedEventHandler::<Radio, IInspectable>::new(
                move |_, _| {
                    let _ = notifications.send(generation);
                    Ok(())
                },
            ))?;
            self.registrations.push(Registration { radio, token });
        }
        self.read_states();
        Ok(())
    }

    fn read_states(&mut self) {
        self.state = self.observed_states();
    }

    fn observed_states(&self) -> AdapterState {
        let states: Vec<AdapterState> = self
            .registrations
            .iter()
            .map(|registration| match registration.radio.State() {
                Ok(RadioState::On) => AdapterState::On,
                Ok(RadioState::Off) => AdapterState::Off,
                Ok(RadioState::Disabled) => AdapterState::Disabled,
                Ok(state) => AdapterState::Unknown(format!(
                    "Windows reported unknown Bluetooth radio state {}.",
                    state.0
                )),
                Err(error) => {
                    AdapterState::Unknown(format!("Couldn't read Bluetooth radio state: {error}"))
                }
            })
            .collect();
        aggregate_adapter_states(&states)
    }
}

impl Drop for RadioMonitor {
    fn drop(&mut self) {
        self.registrations.clear();
        if let Some(query) = &self.query {
            // Shutdown doesn't claim cancellation completed or roll back state.
            let _ = query.operation.Cancel();
        }
    }
}
