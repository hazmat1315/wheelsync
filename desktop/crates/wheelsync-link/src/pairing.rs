//! First-time pairing with a 6-digit PIN shown on the desktop; afterwards the client
//! presents a 128-bit token in `Hello`.

use std::collections::HashMap;
use std::path::PathBuf;

/// Consecutive wrong PINs (server-wide) before the PIN rotates and sessions are dropped.
pub const MAX_PIN_ATTEMPTS: u8 = 5;

#[derive(Debug, Clone, PartialEq)]
pub enum PinOutcome {
    Accepted {
        token: String,
    },
    Rejected {
        attempts_remaining: u8,
    },
    /// Too many failures: the PIN has been rotated.
    Locked,
}

pub struct Pairing {
    tokens: HashMap<String, String>,
    path: Option<PathBuf>,
    pin: String,
    fixed_pin: Option<String>,
    failures: u8,
}

fn random_bytes() -> [u8; 16] {
    *uuid::Uuid::new_v4().as_bytes()
}

fn random_pin() -> String {
    let b = random_bytes();
    let n = u64::from_le_bytes(b[..8].try_into().unwrap()) % 1_000_000;
    format!("{n:06}")
}

fn hex(b: &[u8]) -> String {
    crate::mdns::hex(b)
}

/// Comparison time independent of where the first mismatch is.
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

impl Pairing {
    pub fn new(path: Option<PathBuf>, fixed_pin: Option<String>) -> Pairing {
        let tokens = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| {
                v.get("clients")?.as_object().map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
            })
            .unwrap_or_default();
        let pin = fixed_pin.clone().unwrap_or_else(random_pin);
        Pairing {
            tokens,
            path,
            pin,
            fixed_pin,
            failures: 0,
        }
    }

    pub fn current_pin(&self) -> &str {
        &self.pin
    }

    pub fn is_paired(&self, client_id: &[u8; 16], token: &str) -> bool {
        !token.is_empty()
            && self
                .tokens
                .get(&hex(client_id))
                .is_some_and(|t| ct_eq(t, token))
    }

    pub fn try_pin(&mut self, client_id: &[u8; 16], pin: &str) -> PinOutcome {
        if ct_eq(pin.trim(), &self.pin) {
            self.failures = 0;
            let token = hex(&random_bytes());
            self.tokens.insert(hex(client_id), token.clone());
            self.save();
            self.rotate();
            return PinOutcome::Accepted { token };
        }
        self.failures += 1;
        if self.failures >= MAX_PIN_ATTEMPTS {
            self.failures = 0;
            self.rotate();
            PinOutcome::Locked
        } else {
            PinOutcome::Rejected {
                attempts_remaining: MAX_PIN_ATTEMPTS - self.failures,
            }
        }
    }

    fn rotate(&mut self) {
        self.pin = self.fixed_pin.clone().unwrap_or_else(random_pin);
    }

    pub fn revoke_all(&mut self) {
        self.tokens.clear();
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let clients: serde_json::Map<String, serde_json::Value> = self
            .tokens
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect();
        let json = serde_json::json!({ "clients": clients });
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(path, json.to_string()) {
            tracing::warn!("could not persist pairings to {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_flow_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pairings.json");
        let mut p = Pairing::new(Some(file.clone()), None);
        let pin = p.current_pin().to_owned();
        assert_eq!(pin.len(), 6);
        assert!(pin.chars().all(|c| c.is_ascii_digit()));
        let id = [7u8; 16];
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        assert_eq!(
            p.try_pin(&id, wrong),
            PinOutcome::Rejected {
                attempts_remaining: 4
            }
        );
        let PinOutcome::Accepted { token } = p.try_pin(&id, &pin) else {
            panic!()
        };
        assert_eq!(token.len(), 32);
        assert!(p.is_paired(&id, &token));
        assert!(!p.is_paired(&id, ""));
        assert!(!p.is_paired(&[8u8; 16], &token));
        // Reload from disk.
        let p2 = Pairing::new(Some(file), None);
        assert!(p2.is_paired(&id, &token));
    }

    #[test]
    fn lockout_rotates_pin() {
        let mut p = Pairing::new(None, None);
        let id = [1u8; 16];
        let first = p.current_pin().to_owned();
        let wrong = if first == "000000" {
            "111111"
        } else {
            "000000"
        };
        for remaining in (1..MAX_PIN_ATTEMPTS).rev() {
            assert_eq!(
                p.try_pin(&id, wrong),
                PinOutcome::Rejected {
                    attempts_remaining: remaining
                }
            );
        }
        assert_eq!(p.try_pin(&id, wrong), PinOutcome::Locked);
        // The old PIN is (almost certainly) no longer valid; a fresh PIN was generated.
        assert_eq!(p.current_pin().len(), 6);
        p.revoke_all();
        assert!(p.tokens.is_empty());
    }
}
