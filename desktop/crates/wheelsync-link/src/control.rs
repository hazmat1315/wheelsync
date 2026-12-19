//! Which device drives the engine (PROTOCOL.md §5.4). At most one paired device is the active
//! controller. The role belongs to the device, not the connection, so it survives a reconnect.
//!
//! Lock order: `ServerShared::control` before `ServerShared::status`.

use crate::{ClientId, ServerShared};
use wheelsync_core::protocol::{ControlRole, Message};
use wheelsync_core::{ControlEvent, DeckId, NUM_DECKS, TransportAction};

#[derive(Default)]
pub(crate) struct Control {
    holder: Option<ClientId>,
    /// Platters and CUE buttons the holder is pressing. Its release messages are refused once
    /// it has lost the role, so the server lets go for it.
    platter_held: [bool; NUM_DECKS],
    cue_held: [bool; NUM_DECKS],
}

pub(crate) enum Refused {
    NotActive,
    QueueFull,
}

impl ServerShared {
    /// Mark a session as paired. Its device gets control if no other device is there.
    pub fn session_paired(&self, session_id: u32, client: ClientId) {
        // Held throughout, so that of two devices arriving together exactly one gets control.
        let mut control = self.control.lock().unwrap();
        let alone = {
            let mut status = self.status.lock().unwrap();
            for c in status.clients.iter_mut() {
                c.paired |= c.session_id == session_id;
            }
            !status
                .clients
                .iter()
                .any(|c| c.paired && c.client_id != client)
        };
        if alone {
            self.hand_over(&mut control, client);
        }
        self.mark_active(&control);
    }

    /// Make a device the active controller. Does nothing if it already is.
    pub fn take_control(&self, client: ClientId) {
        let mut control = self.control.lock().unwrap();
        self.hand_over(&mut control, client);
        self.mark_active(&control);
    }

    pub fn is_active(&self, client: ClientId) -> bool {
        self.control.lock().unwrap().holder == Some(client)
    }

    /// Pass a control on to the engine if the device is in control. Checked and queued under
    /// one lock, so nothing from the old controller can land after a handover.
    pub fn apply_control(&self, client: ClientId, ev: ControlEvent) -> Result<(), Refused> {
        let mut control = self.control.lock().unwrap();
        if control.holder != Some(client) {
            return Err(Refused::NotActive);
        }
        if !self.ctx.engine.control(ev) {
            return Err(Refused::QueueFull);
        }
        match ev {
            ControlEvent::JogTouch { deck, touched } => {
                control.platter_held[deck.index()] = touched;
            }
            ControlEvent::Transport { deck, action } => match action {
                TransportAction::CueDown => control.cue_held[deck.index()] = true,
                TransportAction::CueUp => control.cue_held[deck.index()] = false,
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    /// The ControlRole message that describes the current situation to a session.
    pub fn role_message(&self, session_id: u32) -> Message {
        let status = self.status.lock().unwrap();
        let active = status
            .clients
            .iter()
            .any(|c| c.session_id == session_id && c.active);
        Message::ControlRole {
            role: if active {
                ControlRole::Active
            } else {
                ControlRole::Viewer
            },
            controller: status.active_device().unwrap_or_default().to_owned(),
        }
    }

    fn hand_over(&self, control: &mut Control, client: ClientId) {
        if control.holder == Some(client) {
            return;
        }
        control.holder = Some(client);
        let engine = &self.ctx.engine;
        for deck in DeckId::ALL {
            let i = deck.index();
            if control.platter_held[i] {
                let touched = false;
                control.platter_held[i] = !engine.control(ControlEvent::JogTouch { deck, touched });
            }
            if control.cue_held[i] {
                let action = TransportAction::CueUp;
                control.cue_held[i] = !engine.control(ControlEvent::Transport { deck, action });
            }
        }
    }

    fn mark_active(&self, control: &Control) {
        let mut status = self.status.lock().unwrap();
        for c in status.clients.iter_mut() {
            let active = c.paired && control.holder == Some(c.client_id);
            if active && !c.active {
                tracing::info!("'{}' is in control", c.device_name);
            }
            c.active = active;
        }
    }
}
