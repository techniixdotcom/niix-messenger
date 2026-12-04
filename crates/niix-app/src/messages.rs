//! What went wrong, in words for people, in their language.
//!
//! The errors themselves keep short English descriptions for logs; these are what the apps show.

use niix_core::engine::EngineError;
use niix_core::session::SessionError;

use crate::AppError;
use crate::i18n::{tr, trn};

/// A sentence saying what went wrong, for showing.
pub trait Describe {
    /// The sentence, in the current language.
    fn describe(&self) -> String;
}

impl Describe for AppError {
    fn describe(&self) -> String {
        match self {
            Self::Update(_) => tr("The update couldn't be checked or downloaded. Try again later."),
            Self::WrongPasscode => tr("That passcode isn't right."),
            Self::Wait(seconds) => wait_text(*seconds),
            Self::PasscodeTooShort => tr("The passcode is too short."),
            Self::WrongStage => tr("That isn't possible right now."),
            Self::NameNeeded => tr("A name is needed."),
            Self::Damaged(_) => tr("The stored data can't be opened. It may be damaged."),
            Self::Io(_) => tr("Something couldn't be read or saved on this device."),
            Self::Tor(_) => tr("Tor couldn't be started."),
            Self::PassphraseTooShort => tr("The passphrase needs at least 12 characters."),
            Self::WrongPassphrase => tr("That passphrase doesn't open this backup."),
            Self::NotABackup => tr("That file isn't a NiiX backup."),
            Self::BackupDamaged => tr("The backup is damaged or incomplete, so nothing was changed."),
            Self::DuressIsPasscode => tr("The duress passcode has to be different from your passcode."),
        }
    }
}

impl AppError {
    /// What went wrong underneath, for the few errors where that is all there is to go on: a
    /// line for the setup console and for bug reports. It names no keys and no contents.
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::Damaged(detail) => Some(detail.clone()),
            Self::Io(e) => Some(e.to_string()),
            Self::Tor(e) => Some(e.to_string()),
            _ => None,
        }
    }

    /// [`Describe::describe`], with [`AppError::detail`] under it where there is one.
    pub fn describe_with_detail(&self) -> String {
        match self.detail() {
            Some(detail) if !detail.is_empty() => format!("{}\n({detail})", self.describe()),
            _ => self.describe(),
        }
    }
}

/// "Too many wrong passcodes. Try again in …", for a wait of `seconds`.
pub fn wait_text(seconds: u64) -> String {
    if seconds > 60 {
        let minutes = seconds.div_ceil(60);
        trn(
            "Too many wrong passcodes. Try again in {count} minute.",
            "Too many wrong passcodes. Try again in {count} minutes.",
            minutes,
            &[],
        )
    } else {
        trn(
            "Too many wrong passcodes. Try again in {count} second.",
            "Too many wrong passcodes. Try again in {count} seconds.",
            seconds,
            &[],
        )
    }
}

impl Describe for EngineError {
    fn describe(&self) -> String {
        match self {
            Self::NotFound => tr("That isn't there any more."),
            Self::Invalid(reason) => invalid(reason),
            Self::KeyMismatch => {
                tr("That contact is already here with a different safety number. Check the code with them.")
            }
            Self::TooLarge => tr("That file is too large. The limit is 100 MB."),
            Self::NotHere => tr("That file isn't on this device."),
            Self::Session(SessionError::IdentityChanged) => {
                tr("Their safety number has changed. Check it with them before writing again.")
            }
            Self::Session(_) => tr("The message couldn't be encrypted or decrypted."),
            Self::Storage(_) => tr("Something couldn't be read or saved on this device."),
        }
    }
}

/// Why a request was refused, from the engine's short reason.
fn invalid(reason: &str) -> String {
    match reason {
        "already in a call" => tr("You're already in a call."),
        "calls not allowed" => {
            tr("Calls aren't on with this contact. Turn them on in the chat's menu; they have to do the same.")
        }
        "verify before allowing calls" => {
            tr("Compare safety numbers with them and mark them verified before turning calls on.")
        }
        "blocked contact" => tr("You've blocked this contact. Unblock them first."),
        "calls are one to one" => tr("Calls are one to one."),
        "caption too long" => tr("The caption is too long."),
        "damaged link secret" => tr("The link didn't work. Start linking again."),
        "empty message" => tr("The message is empty."),
        "empty name" | "name" => tr("A name is needed."),
        "message too long" => tr("The message is too long."),
        "no members" => tr("Choose at least one person."),
        "not in this group" => tr("You're no longer in this group."),
        "only accepted contacts can be called" => tr("Accept their message request before calling."),
        "only the admin can remove people" => tr("Only the group's admin can remove people."),
        "only the main device can link others" | "only the main device can unlink others" => {
            tr("Only your main device can do that.")
        }
        "sound isn't available" => tr("Sound isn't available on this device."),
        "that device is already linked" => tr("That device is already linked."),
        "that is a contact's code" => tr("That is a contact's code, not a device's."),
        "that is your own code" => tr("That is your own code."),
        "this device isn't linked yet" => tr("This device isn't linked yet."),
        "this device was unlinked" => tr("This device was unlinked from your account."),
        "timer too long" => tr("That timer is too long."),
        "too many linked devices" => tr("You already have the most linked devices allowed."),
        "too many members" => tr("A group can have at most 50 people."),
        "not ringing" | "not started" => tr("That call has ended."),
        _ => tr("That didn't work."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reason_has_its_own_words() {
        // Reasons the engine gives that people may see, each with a sentence of its own.
        for reason in [
            "already in a call",
            "calls not allowed",
            "verify before allowing calls",
            "blocked contact",
            "calls are one to one",
            "caption too long",
            "damaged link secret",
            "empty message",
            "empty name",
            "message too long",
            "no members",
            "not in this group",
            "only accepted contacts can be called",
            "only the admin can remove people",
            "only the main device can link others",
            "sound isn't available",
            "that device is already linked",
            "that is a contact's code",
            "that is your own code",
            "this device isn't linked yet",
            "this device was unlinked",
            "timer too long",
            "too many linked devices",
            "too many members",
        ] {
            assert_ne!(invalid(reason), "That didn't work.", "{reason}");
        }
    }
}
