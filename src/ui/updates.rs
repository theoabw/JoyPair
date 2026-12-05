use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use gpui::{Context, Div, FontWeight, div, prelude::*};

use super::{PairingApp, theme};
use crate::updater::{self, StagedUpdate};

type CheckResult = Result<Option<StagedUpdate>, String>;

enum Status {
    Current,
    Checking(Receiver<CheckResult>),
    Ready(StagedUpdate),
    Failed(String),
    Restarting,
}

pub(super) struct Updates {
    status: Status,
    next_check: Instant,
}

impl Updates {
    pub fn new() -> Self {
        let mut updates = Self {
            status: Status::Current,
            next_check: Instant::now(),
        };
        updates.check();
        updates
    }

    fn check(&mut self) {
        let (send, receive) = mpsc::channel();
        self.next_check = Instant::now() + Duration::from_secs(24 * 60 * 60);
        self.status = match std::thread::Builder::new()
            .name("joypair-updates".into())
            .spawn(move || {
                let result = updater::check_and_stage().map_err(|error| error.to_string());
                let _ = send.send(result);
            }) {
            Ok(_) => Status::Checking(receive),
            Err(error) => Status::Failed(error.to_string()),
        };
    }

    pub fn ready(&self) -> bool {
        matches!(self.status, Status::Ready(_))
    }

    pub fn poll(&mut self) {
        if let Status::Checking(receiver) = &self.status {
            self.status = match receiver.try_recv() {
                Ok(Ok(Some(update))) => Status::Ready(update),
                Ok(Ok(None)) => Status::Current,
                Ok(Err(error)) => Status::Failed(error),
                Err(TryRecvError::Disconnected) => {
                    Status::Failed("The update check stopped.".into())
                }
                Err(TryRecvError::Empty) => return,
            };
        } else if matches!(self.status, Status::Current | Status::Failed(_))
            && Instant::now() >= self.next_check
        {
            self.check();
        }
    }
}

impl PairingApp {
    pub(super) fn updates_card(&self, updates: &Updates, cx: &mut Context<Self>) -> Div {
        let status = match &updates.status {
            Status::Current => "JoyPair is up to date.".into(),
            Status::Checking(_) => "Checking for and downloading updates…".into(),
            Status::Ready(update) => format!(
                "JoyPair {} is ready. Restart when you're done using your controllers.",
                update.version
            ),
            Status::Failed(error) => format!("Couldn't prepare an update. {error}"),
            Status::Restarting => "Restarting JoyPair…".into(),
        };
        let mut card = theme::card()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .child("Software updates"),
            )
            .child(theme::muted(status));
        if updates.ready() {
            card = card.child(
                div().child(theme::button(
                    "restart-to-update",
                    "Restart to update",
                    !self.quitting
                        && !self.direct_hci_snapshot.driver_busy
                        && self
                            .state
                            .snapshot
                            .as_ref()
                            .is_none_or(|snapshot| snapshot.busy.is_none()),
                    theme::Tone::Primary,
                    cx.listener(|this, _, _, cx| {
                        if let Some(updates) = &mut this.updates
                            && updates.ready()
                            && let Status::Ready(update) =
                                std::mem::replace(&mut updates.status, Status::Restarting)
                        {
                            match update.restart() {
                                Ok(()) => {
                                    this.quitting = true;
                                    cx.quit();
                                }
                                Err(error) => updates.status = Status::Failed(error.to_string()),
                            }
                            cx.notify();
                        }
                    }),
                )),
            );
        } else if matches!(updates.status, Status::Current | Status::Failed(_)) {
            card = card.child(div().child(theme::button(
                "check-for-update",
                "Check for updates",
                true,
                theme::Tone::Secondary,
                cx.listener(|this, _, _, cx| {
                    if let Some(updates) = &mut this.updates
                        && matches!(updates.status, Status::Current | Status::Failed(_))
                    {
                        updates.check();
                        cx.notify();
                    }
                }),
            )));
        }
        card
    }
}
