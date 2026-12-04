//! The application layer: everything between "the program started" and "here is the engine".
//!
//! Both apps go through the same three states, and this crate is where they live:
//!
//! - **New**: nothing on the device yet. [`App::create`] makes the account.
//! - **Locked**: the data is there, encrypted. [`App::unlock`] opens it.
//! - **Open**: the engine is running and Tor is connecting or connected.
//!
//! A platform supplies two things: a directory private to the app, and a 32-byte *device secret*
//! from its keystore. Everything else is here, so the two apps can't differ in how they treat
//! keys.
//!
//! On disk, under the data directory:
//!
//! ```text
//! vault       the wrapped master key (see niix_core::vault)
//! niix.db     the encrypted database
//! files/      attachments, each encrypted with a key of its own
//! tor/state   Tor's own state: guards, and nothing that identifies this device
//! tor/cache   Tor's directory cache
//! prefs       the theme and the like, readable before unlocking (see [`prefs`])
//! locked      what receiving while locked needs (see niix_core::locked)
//! inbox       what arrived while locked, until the next unlock
//! attempts    wrong passcodes in a row, and when the last was (see [`throttle`])
//! duress      the duress passcode, or a random one (see [`duress`])
//! used        when NiiX was last open, for "wipe if not used"
//! ```
//!
//! While locked with a passcode, NiiX goes on receiving unless "disconnect when locked" is on:
//! a small service holds this device's onion address and its relay mailboxes, and keeps what
//! arrives, still encrypted, until the app is unlocked (see [`App::lock_now`]).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use niix_core::account::Account;
use niix_core::backup::BackupError;
use niix_core::blob::BlobStore;
use niix_core::db::Database;
use niix_core::engine::Engine;
use niix_core::locked::{LockedInbox, LockedService, LockedSignals, LockedState, locked_key};
use niix_core::update;
use niix_core::vault::{DEVICE_SECRET_LEN, KdfParams, MasterKey, Vault, VaultError};
use niix_tor::{Progress, TorTransport};
use zeroize::Zeroizing;

pub mod duress;
pub mod i18n;
pub mod messages;
pub mod prefs;
pub mod throttle;

pub use niix_core as core;
pub use niix_tor as tor;

/// The engine as the apps use it.
pub type NiixEngine = Engine<TorTransport>;

const VAULT_FILE: &str = "vault";
const DB_FILE: &str = "niix.db";
const DB_KEY_LABEL: &str = "database";
const FILES_DIR: &str = "files";
const EXPIRY_SWEEP: Duration = Duration::from_secs(15);
/// Where a backup is unpacked and checked before it takes the place of anything.
const RESTORE_DIR: &str = "restore";
/// When NiiX was last open, in seconds since 1970.
const USED_FILE: &str = "used";
/// How often a locked NiiX looks whether it has gone unused too long.
const UNUSED_CHECK: Duration = Duration::from_secs(60);
/// How long a wipe has to reach this account's other devices before this one is erased.
const WIPE_REACH: Duration = Duration::from_secs(15);
/// How often, while open, what receiving while locked needs is written down again, so that it is
/// current even if the app is ended without locking.
const LOCKED_REFRESH: Duration = Duration::from_secs(5 * 60);
/// The first and the longest pause before Tor is started again for the locked service.
const LOCKED_RETRY_FIRST: Duration = Duration::from_secs(5);
const LOCKED_RETRY_MOST: Duration = Duration::from_secs(5 * 60);
/// How long, after unlocking to answer, the call has to come through.
const ANSWER_AFTER_UNLOCK: Duration = Duration::from_secs(30);

/// Where the app stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Nothing has been set up on this device.
    New,
    /// Set up, and closed.
    Locked {
        /// True if opening needs the passcode.
        passcode: bool,
    },
    /// Open and running.
    Open,
}

/// What can go wrong setting up, opening or closing.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Checking for or fetching an update failed.
    #[error("{0}")]
    Update(String),
    /// The passcode is wrong.
    #[error("wrong passcode")]
    WrongPasscode,
    /// Too many wrong passcodes: the next try has to wait this many seconds.
    #[error("too many wrong passcodes; try again in {0} s")]
    Wait(u64),
    /// The passcode is too short.
    #[error("the passcode is too short")]
    PasscodeTooShort,
    /// The app is not in the state this needs: creating when already set up, unlocking when
    /// open, and so on.
    #[error("not possible right now")]
    WrongStage,
    /// The name is empty.
    #[error("a name is needed")]
    NameNeeded,
    /// The data on disk can't be read: damaged, or made on another device.
    #[error("the stored data can't be opened: {0}")]
    Damaged(String),
    /// A file couldn't be read or written.
    #[error("storage error: {0}")]
    Io(#[from] std::io::Error),
    /// Tor couldn't be started.
    #[error(transparent)]
    Tor(#[from] niix_tor::TorError),
    /// A backup's passphrase is too short.
    #[error("the passphrase is too short")]
    PassphraseTooShort,
    /// The passphrase doesn't open the backup.
    #[error("wrong passphrase")]
    WrongPassphrase,
    /// The file isn't a NiiX backup.
    #[error("not a NiiX backup")]
    NotABackup,
    /// The backup is damaged or cut short.
    #[error("the backup is damaged")]
    BackupDamaged,
    /// The duress passcode can't be the same as the real one.
    #[error("the duress passcode is the passcode")]
    DuressIsPasscode,
}

/// An update found by [`App::check_update`].
#[derive(Debug, Clone)]
pub struct FoundUpdate {
    /// Its signed notice.
    pub notice: update::Notice,
    /// True if it is a pre-release.
    pub prerelease: bool,
}

/// Where NiiX's source code is.
pub const SOURCE_URL: &str = "https://github.com/techniixdotcom/niix-messenger";
/// Where bugs are reported and features asked for.
pub const FEEDBACK_URL: &str = "https://github.com/techniixdotcom/niix-messenger/issues";
/// The Monero address donations go to. Check it against the project page before sending.
pub const DONATION_ADDRESS: &str =
    "47rUgJ3q7DvUTWDQQ2BteSRxLDkLutV78YziycFagKnP1S7wnT9T9R6fo5ti6zFh6BcLfxNYDJsGqJXq85GghUnRNSwXX19";
/// This version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

impl From<BackupError> for AppError {
    fn from(e: BackupError) -> Self {
        match e {
            BackupError::TooShort => Self::PassphraseTooShort,
            BackupError::WrongPassphrase => Self::WrongPassphrase,
            BackupError::NotABackup => Self::NotABackup,
            BackupError::Damaged => Self::BackupDamaged,
            BackupError::Io(e) => Self::Io(e),
            BackupError::Database(e) => Self::Damaged(e),
        }
    }
}

impl From<VaultError> for AppError {
    fn from(e: VaultError) -> Self {
        match e {
            VaultError::WrongPasscode | VaultError::PasscodeMismatch => Self::WrongPasscode,
            VaultError::PasscodeTooShort => Self::PasscodeTooShort,
            other => Self::Damaged(other.to_string()),
        }
    }
}

struct Open {
    engine: NiixEngine,
    master: MasterKey,
}

type Service = Arc<LockedService<TorTransport>>;

/// The locked service, while it runs: starting Tor, then serving.
struct Locked {
    starting: tokio::task::JoinHandle<()>,
    service: Arc<Mutex<Option<Service>>>,
}

/// The app.
pub struct App {
    runtime: tokio::runtime::Runtime,
    dir: PathBuf,
    device_secret: Zeroizing<[u8; DEVICE_SECRET_LEN]>,
    kdf: KdfParams,
    open: Arc<Mutex<Option<Open>>>,
    locked: Arc<Mutex<Option<Locked>>>,
    signals: LockedSignals,
}

impl App {
    /// The app over `dir`, a directory only this app can read, with the platform's device secret.
    /// If it is locked with a passcode, it starts receiving while locked (see [`App::lock_now`]).
    pub fn new(dir: &Path, device_secret: [u8; DEVICE_SECRET_LEN]) -> Result<Self, AppError> {
        let app = Self::with_kdf(dir, device_secret, KdfParams::DEFAULT)?;
        app.erase_if_unused();
        app.start_locked();
        app.watch_unused();
        Ok(app)
    }

    /// As [`App::new`], with explicit key-stretching parameters. For tests, which can't afford
    /// half a second per unlock.
    pub fn with_kdf(dir: &Path, device_secret: [u8; DEVICE_SECRET_LEN], kdf: KdfParams) -> Result<Self, AppError> {
        std::fs::create_dir_all(dir)?;
        restrict_dir(dir)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            // Two threads carry Tor and the engine comfortably; more only costs memory.
            .worker_threads(2)
            .thread_name("niix")
            .enable_all()
            .build()?;
        Ok(Self {
            runtime,
            dir: dir.to_path_buf(),
            device_secret: Zeroizing::new(device_secret),
            kdf,
            open: Arc::new(Mutex::new(None)),
            locked: Arc::new(Mutex::new(None)),
            signals: LockedSignals::default(),
        })
    }

    /// Where the app stands.
    pub fn stage(&self) -> Stage {
        if self.lock().is_some() {
            return Stage::Open;
        }
        match self.read_vault() {
            Ok(Some(vault)) => Stage::Locked { passcode: vault.has_passcode() },
            // A vault that can't be read is still "set up": saying "new" would invite the user
            // to create an account over their data.
            Err(_) => Stage::Locked { passcode: true },
            Ok(None) => Stage::New,
        }
    }

    /// Sets the app up: a new account, called `name`, protected by `passcode` if one is given.
    /// Leaves the app open.
    pub fn create(&self, name: &str, passcode: Option<&str>) -> Result<(), AppError> {
        if self.stage() != Stage::New {
            return Err(AppError::WrongStage);
        }
        if name.trim().is_empty() {
            return Err(AppError::NameNeeded);
        }
        let (vault, master) = Vault::create(passcode, &self.device_secret, self.kdf)?;
        clear_database(&self.dir)?;
        let db = Database::open(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL))
            .map_err(|e| AppError::Damaged(e.to_string()))?;
        let account = Account::generate().map_err(|e| AppError::Damaged(e.to_string()))?;
        account.save(&db).map_err(|e| AppError::Damaged(e.to_string()))?;
        self.finish_setup(db, account, &vault, master, Some(name))?;
        self.after_setup()
    }

    /// The last steps of setting up: Tor and the engine started, the name set, and only then the
    /// vault written, so the app counts as set up only once it works. If any step fails,
    /// everything written is removed again and the app is still new: setting up can simply be
    /// tried again, instead of leaving an account that can never open.
    fn finish_setup(
        &self,
        db: Database,
        account: Account,
        vault: &Vault,
        master: MasterKey,
        name: Option<&str>,
    ) -> Result<(), AppError> {
        let undo = |dir: &Path| {
            let _ = remove_file(&dir.join(VAULT_FILE));
            let _ = clear_database(dir);
            let _ = niix_tor::remove_tor_directory(&dir.join(FILES_DIR));
        };
        let engine = match self.start_engine(db, account) {
            Ok(engine) => engine,
            Err(e) => {
                niix_core::diag::note(format!("Setting up failed: {e:?}"));
                undo(&self.dir);
                return Err(e);
            }
        };
        let named = name.map_or(Ok(()), |name| engine.set_name(name).map_err(|_| AppError::NameNeeded));
        let written = named.and_then(|()| Ok(write_private(&self.dir.join(VAULT_FILE), &vault.to_bytes())?));
        if let Err(e) = written {
            niix_core::diag::note(format!("Setting up failed: {e:?}"));
            engine.shutdown();
            undo(&self.dir);
            return Err(e);
        }
        *self.lock() = Some(Open { engine, master });
        Ok(())
    }

    /// Writes an encrypted backup of everything to `to`, with a passphrase of at least twelve
    /// characters. Slow: call off the main thread.
    pub fn backup(&self, passphrase: &str, to: &Path) -> Result<(), AppError> {
        let engine = self.engine().ok_or(AppError::WrongStage)?;
        Ok(engine.backup(passphrase, self.kdf, to, &self.dir)?)
    }

    /// Sets the app up from a backup, protected by `passcode` if one is given, and leaves it
    /// open. Nothing changes until the whole backup has been read and checked. Slow: call off
    /// the main thread.
    pub fn restore(&self, passphrase: &str, from: &Path, passcode: Option<&str>) -> Result<(), AppError> {
        if self.stage() != Stage::New {
            return Err(AppError::WrongStage);
        }
        let staging = self.dir.join(RESTORE_DIR);
        niix_tor::remove_tor_directory(&staging)?;
        std::fs::create_dir_all(&staging)?;
        restrict_dir(&staging)?;
        let restored = self.restore_from(passphrase, from, passcode, &staging);
        let cleaned = niix_tor::remove_tor_directory(&staging);
        restored?;
        cleaned?;
        self.after_setup()
    }

    /// Replaces the account on this device with the one in the backup at `path`, with the
    /// given passcode. The backup is opened and checked first, so a wrong passphrase or a
    /// damaged file changes nothing. Settings stay. Slow: call off the main thread.
    pub fn replace_from_backup(&self, passphrase: &str, from: &Path, passcode: Option<&str>) -> Result<(), AppError> {
        let staging = self.dir.join(RESTORE_DIR);
        niix_tor::remove_tor_directory(&staging)?;
        std::fs::create_dir_all(&staging)?;
        restrict_dir(&staging)?;
        let checked =
            niix_core::backup::unpack(passphrase, from, &staging).map_err(AppError::from).and_then(|unpacked| {
                let db = Database::open(&unpacked.db, &unpacked.db_key).map_err(|_| AppError::BackupDamaged)?;
                Account::load(&db).map_err(|_| AppError::BackupDamaged)?.ok_or(AppError::BackupDamaged)?;
                Ok(())
            });
        let cleaned = niix_tor::remove_tor_directory(&staging);
        checked?;
        cleaned?;
        self.erase(false)?;
        self.restore(passphrase, from, passcode)
    }

    fn restore_from(
        &self,
        passphrase: &str,
        from: &Path,
        passcode: Option<&str>,
        staging: &Path,
    ) -> Result<(), AppError> {
        let unpacked = niix_core::backup::unpack(passphrase, from, staging)?;
        let restored = Database::open(&unpacked.db, &unpacked.db_key).map_err(|_| AppError::BackupDamaged)?;
        Account::load(&restored).map_err(|_| AppError::BackupDamaged)?.ok_or(AppError::BackupDamaged)?;
        let (vault, master) = Vault::create(passcode, &self.device_secret, self.kdf)?;
        clear_database(&self.dir)?;
        restored
            .export(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL))
            .map_err(|e| AppError::Damaged(e.to_string()))?;
        drop(restored);
        let files = self.dir.join(FILES_DIR);
        std::fs::create_dir_all(&files)?;
        for entry in std::fs::read_dir(&unpacked.files)?.flatten() {
            std::fs::rename(entry.path(), files.join(entry.file_name()))?;
        }
        let db = Database::open(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL))
            .map_err(|e| AppError::Damaged(e.to_string()))?;
        let account = Account::load(&db)
            .map_err(|e| AppError::Damaged(e.to_string()))?
            .ok_or_else(|| AppError::Damaged("no account".into()))?;
        self.finish_setup(db, account, &vault, master, None)
    }

    /// Sets up this device to be linked to an account on another device, instead of starting
    /// one. It then shows a link code ([`niix_core::engine::Engine::link_code`]) until the main
    /// device has taken it in; its name, contacts and groups come from there.
    pub fn create_linked(&self, passcode: Option<&str>) -> Result<(), AppError> {
        if self.stage() != Stage::New {
            return Err(AppError::WrongStage);
        }
        let (vault, master) = Vault::create(passcode, &self.device_secret, self.kdf)?;
        clear_database(&self.dir)?;
        let db = Database::open(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL))
            .map_err(|e| AppError::Damaged(e.to_string()))?;
        let account = Account::generate().map_err(|e| AppError::Damaged(e.to_string()))?;
        account.save(&db).map_err(|e| AppError::Damaged(e.to_string()))?;
        niix_core::devices::start_waiting(&db).map_err(|e| AppError::Damaged(e.to_string()))?;
        self.finish_setup(db, account, &vault, master, None)?;
        self.after_setup()
    }

    /// Opens the app. Slow on purpose when there is a passcode (about half a second): call it
    /// off the UI thread.
    pub fn unlock(&self, passcode: Option<&str>) -> Result<(), AppError> {
        if self.lock().is_some() {
            return Err(AppError::WrongStage);
        }
        if self.erase_if_unused() {
            return Ok(());
        }
        let vault = self.read_vault()?.ok_or(AppError::WrongStage)?;
        if vault.has_passcode() {
            let wait = throttle::remaining(&self.dir);
            if wait > 0 {
                return Err(AppError::Wait(wait));
            }
        }
        let master = match vault.unlock(passcode, &self.device_secret) {
            Ok(master) => master,
            Err(e) => {
                let e = AppError::from(e);
                if matches!(e, AppError::WrongPasscode) && vault.has_passcode() {
                    // The duress passcode: everything goes, and a new account opens under it.
                    if let Some(entered) = passcode
                        && let Some(decoy) = duress::check(&self.dir, entered, &self.device_secret)
                    {
                        self.erase(false)?;
                        self.create(&decoy, Some(entered))?;
                        self.seed_decoy();
                        return Ok(());
                    }
                    throttle::failed(&self.dir)?;
                }
                return Err(e);
            }
        };
        throttle::succeeded(&self.dir)?;
        let db = Database::open(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL))
            .map_err(|e| AppError::Damaged(e.to_string()))?;
        let account = Account::load(&db)
            .map_err(|e| AppError::Damaged(e.to_string()))?
            .ok_or_else(|| AppError::Damaged("no account".into()))?;
        // Only now, with the passcode right, does the locked service give way: a wrong guess
        // must not take this device off the network.
        let caught_up = self.stop_locked();
        let engine = match self.start_engine(db, account) {
            Ok(engine) => engine,
            Err(e) => {
                self.start_locked();
                return Err(e);
            }
        };
        let mut open = self.lock();
        if open.is_some() {
            engine.shutdown();
            return Err(AppError::WrongStage);
        }
        // What arrived while locked is taken in as if it had just arrived.
        engine.adopt_caught_up(&caught_up);
        let inbox = LockedInbox::new(&self.dir, &locked_key(&self.device_secret));
        for deliver in engine.take_locked(inbox.take()) {
            // Not stored this time (the disk was full, say): kept for the next unlock.
            let _ = inbox.push(&deliver);
        }
        // A wipe from afar waited in the inbox: nothing is shown.
        if engine.wipe_requested() {
            drop(open);
            engine.shutdown();
            return self.erase(true);
        }
        *open = Some(Open { engine, master });
        drop(open);
        mark_used(&self.dir);
        self.save_locked_state();
        Ok(())
    }

    /// Closes the app: the engine stops, Tor disconnects, and the keys leave memory.
    ///
    /// With a passcode, and unless "disconnect when locked" is on, a locked service then takes
    /// over this device's onion address and relay mailboxes with a Tor of its own. It keeps what
    /// arrives, still encrypted, for the next unlock; files and calls wait until then.
    pub fn lock_now(&self) {
        niix_core::diag::clear();
        let Some(open) = self.lock().take() else { return };
        self.write_locked_state(&open.engine);
        open.engine.shutdown();
        drop(open);
        self.start_locked();
    }

    /// Wakes each time something arrives while locked, for a notification that says no more
    /// than that.
    pub fn arrived_while_locked(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.signals.arrived)
    }

    /// True while a call rings and NiiX is locked. Who is calling can't be known until it is
    /// unlocked: then [`App::answer_next_call`] answers it as it comes through.
    pub fn ringing_while_locked(&self) -> tokio::sync::watch::Receiver<bool> {
        self.signals.ringing.subscribe()
    }

    /// Turns down the call ringing while locked.
    pub fn decline_locked_call(&self) {
        self.signals.decline.notify_waiters();
    }

    /// After unlocking to answer a call that rang while locked: answers it as it comes through.
    pub fn answer_next_call(&self) {
        if let Some(engine) = self.engine() {
            engine.answer_next_call(ANSWER_AFTER_UNLOCK);
        }
    }

    /// True while the locked service is running or starting.
    pub fn receiving_while_locked(&self) -> bool {
        self.locked_slot().is_some()
    }

    /// The engine, while the app is open.
    pub fn engine(&self) -> Option<NiixEngine> {
        self.lock().as_ref().map(|open| open.engine.clone())
    }

    /// How far Tor has got in connecting, while the app is open.
    pub fn tor_progress(&self) -> Option<Progress> {
        self.lock().as_ref().map(|open| open.engine.transport().progress())
    }

    /// Seconds until a passcode may be tried again, after too many wrong ones; 0 if now.
    pub fn passcode_wait(&self) -> u64 {
        throttle::remaining(&self.dir)
    }

    /// True if opening the app needs a passcode.
    pub fn has_passcode(&self) -> bool {
        matches!(self.read_vault(), Ok(Some(vault)) if vault.has_passcode())
    }

    /// Sets, changes or removes (`None`) the passcode. The app must be open; nothing but the
    /// vault is rewritten.
    pub fn set_passcode(&self, new_passcode: Option<&str>) -> Result<(), AppError> {
        let open = self.lock();
        let open = open.as_ref().ok_or(AppError::WrongStage)?;
        let vault = Vault::rewrap(&open.master, new_passcode, &self.device_secret, self.kdf)?;
        write_private(&self.dir.join(VAULT_FILE), &vault.to_bytes())?;
        Ok(())
    }

    /// Deletes everything: the account, every message, Tor's state. The app is new again.
    pub fn wipe(&self) -> Result<(), AppError> {
        self.erase(true)
    }

    /// Deletes everything here, after asking this account's other devices to erase themselves
    /// and giving that a few seconds to reach them. Slow: call off the main thread.
    pub fn wipe_everywhere(&self) -> Result<(), AppError> {
        if let Some(engine) = self.engine() {
            let _ = self.runtime.block_on(engine.wipe_own_devices(WIPE_REACH));
        }
        self.erase(true)
    }

    /// Sets the duress passcode, and the name of the account it opens; `None` takes it away.
    /// The app must be open, with a passcode, and the duress passcode must differ from it.
    pub fn set_duress(&self, passcode: Option<(&str, &str)>) -> Result<(), AppError> {
        let engine = self.engine().ok_or(AppError::WrongStage)?;
        let vault = self.read_vault()?.ok_or(AppError::WrongStage)?;
        if !vault.has_passcode() {
            return Err(AppError::WrongStage);
        }
        match passcode {
            Some((code, name)) => {
                if code.chars().count() < niix_core::vault::MIN_PASSCODE_CHARS {
                    return Err(AppError::PasscodeTooShort);
                }
                if name.trim().is_empty() {
                    return Err(AppError::NameNeeded);
                }
                if vault.unlock(Some(code), &self.device_secret).is_ok() {
                    return Err(AppError::DuressIsPasscode);
                }
                duress::set(&self.dir, code, name.trim(), &self.device_secret, self.kdf)?;
            }
            None => duress::clear(&self.dir, &self.device_secret, self.kdf)?,
        }
        engine.set_private_flag(DURESS_FLAG, passcode.is_some()).map_err(|e| AppError::Damaged(e.to_string()))
    }

    /// True if a duress passcode is set. Only known while open.
    pub fn has_duress(&self) -> bool {
        self.engine().is_some_and(|e| e.private_flag(DURESS_FLAG))
    }

    /// Gives a decoy account a few ordinary-looking chats, in the app's language.
    fn seed_decoy(&self) {
        let Some(engine) = self.engine() else { return };
        let names = ["Alex", "Sam", "Maria", "Chris", "Lena", "Noah", "Yuki", "Omar"];
        let pick = |n: usize| {
            let at = niix_core::random::array::<1>().map_or(0, |b| usize::from(b[0]));
            names.get(at.wrapping_add(n).checked_rem(names.len()).unwrap_or(0)).copied().unwrap_or("Alex")
        };
        let lines_a = [
            (false, i18n::tr("Are we still on for tomorrow?")),
            (true, i18n::tr("Yes, 7 works for me.")),
            (false, i18n::tr("Great, see you then.")),
        ];
        let lines_b = [(true, i18n::tr("Did you get home all right?")), (false, i18n::tr("Yes, thanks!"))];
        let a: Vec<(bool, &str)> = lines_a.iter().map(|(m, l)| (*m, l.as_str())).collect();
        let b: Vec<(bool, &str)> = lines_b.iter().map(|(m, l)| (*m, l.as_str())).collect();
        let (first, second) = (pick(0), pick(3));
        let _ = engine.seed_decoy(&[
            niix_core::engine::DecoyChat { name: first, lines: &a },
            niix_core::engine::DecoyChat { name: second, lines: &b },
        ]);
    }

    /// Erases everything. `prefs` too, unless this is the duress passcode, where the look and
    /// language staying as they were is part of looking ordinary.
    fn erase(&self, prefs: bool) -> Result<(), AppError> {
        if let Some(open) = self.lock().take() {
            open.engine.shutdown();
        }
        self.stop_locked();
        erase_files(&self.dir, prefs)
    }

    /// Writes what a new account needs beside the database: the duress file, when it was used,
    /// and what receiving while locked needs.
    fn after_setup(&self) -> Result<(), AppError> {
        duress::clear(&self.dir, &self.device_secret, self.kdf)?;
        mark_used(&self.dir);
        self.save_locked_state();
        Ok(())
    }

    /// Erases everything if "wipe if not used" is on and NiiX hasn't been open for that long.
    /// Returns true if it did.
    fn erase_if_unused(&self) -> bool {
        if self.lock().is_some() || !unused_too_long(&self.dir) {
            return false;
        }
        self.erase(true).is_ok()
    }

    /// While the app runs locked, looks every minute whether it has gone unused too long.
    fn watch_unused(&self) {
        let (dir, open, locked) = (self.dir.clone(), Arc::clone(&self.open), Arc::clone(&self.locked));
        self.runtime.spawn(async move {
            loop {
                tokio::time::sleep(UNUSED_CHECK).await;
                let is_open = open.lock().unwrap_or_else(PoisonError::into_inner).is_some();
                if !is_open && unused_too_long(&dir) {
                    stop_locked_in(&locked);
                    let _ = erase_files(&dir, true);
                }
            }
        });
    }

    /// This device's preferences. Readable at any stage, locked or not.
    pub fn prefs(&self) -> prefs::Prefs {
        prefs::Prefs::load(&self.dir)
    }

    /// Changes this device's preferences.
    pub fn set_prefs(&self, prefs: &prefs::Prefs) -> Result<(), AppError> {
        prefs.save(&self.dir)?;
        if prefs.disconnect_when_locked {
            LockedState::delete(&self.dir)?;
            self.stop_locked();
        } else {
            self.save_locked_state();
        }
        Ok(())
    }

    /// Looks for an update for `platform` (`android`), over Tor. Returns the signed notice of
    /// a newer version, if there is one. Slow: call off the main thread.
    ///
    /// With "Include pre-releases" on, the newest pre-release is looked at too, and whichever of
    /// the two is newer is offered: turning it off never goes back to an older version. Over
    /// Tor unless "Update over Tor" is off.
    pub fn check_update(&self, platform: &str) -> Result<Option<FoundUpdate>, AppError> {
        let keys = update::built_in_keys().map_err(|e| AppError::Update(e.to_string()))?;
        let url =
            update::built_in_notice_url().ok_or_else(|| AppError::Update(update::UpdateError::NoKey.to_string()))?;
        let read = |url: &str| -> Result<update::Notice, AppError> {
            let mut text = Vec::new();
            self.fetch(url, update::MAX_NOTICE_BYTES, &mut |piece| {
                text.extend_from_slice(piece);
                Ok(())
            })?;
            let text =
                String::from_utf8(text).map_err(|_| AppError::Update(update::UpdateError::Malformed.to_string()))?;
            update::Notice::verify_any(&text, &keys).map_err(|e| AppError::Update(e.to_string()))
        };
        let wanted = |n: &update::Notice| n.platform == platform && n.code > update::current_code();
        let stable = read(url);
        let pre = match update::built_in_prerelease_url() {
            Some(pre_url) if self.prefs().prereleases => read(pre_url).ok(),
            _ => None,
        };
        let stable = match (stable, &pre) {
            (Ok(notice), _) => Some(notice),
            // The pre-release notice was read: the stable one failing doesn't stop it.
            (Err(_), Some(_)) => None,
            (Err(e), None) => return Err(e),
        };
        let stable = stable.filter(wanted).map(|notice| FoundUpdate { notice, prerelease: false });
        let pre = pre.filter(wanted).map(|notice| FoundUpdate { notice, prerelease: true });
        Ok(match (stable, pre) {
            (Some(s), Some(p)) => Some(if p.notice.code > s.notice.code { p } else { s }),
            (s, p) => s.or(p),
        })
    }

    /// Fetches an update file, over Tor or, if the user chose, an ordinary connection.
    fn fetch(
        &self,
        url: &str,
        max_bytes: u64,
        sink: &mut (dyn FnMut(&[u8]) -> Result<(), String> + Send),
    ) -> Result<(), AppError> {
        let fetched = if self.prefs().update_over_tor {
            let engine = self.engine().ok_or(AppError::WrongStage)?;
            self.runtime.block_on(engine.transport().fetch(url, &update::UPDATE_HOSTS, max_bytes, sink))
        } else {
            self.runtime.block_on(niix_tor::fetch_direct(url, &update::UPDATE_HOSTS, max_bytes, sink))
        };
        fetched.map_err(|e| AppError::Update(e.to_string()))
    }

    /// Downloads the update a notice announces to `to`, over Tor, and checks it is exactly
    /// what the notice says. Anything else is deleted. Slow: call off the main thread.
    pub fn download_update(&self, notice: &update::Notice, to: &Path) -> Result<(), AppError> {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        let mut file = std::fs::File::create(to)?;
        let mut hasher = Sha256::new();
        let fetched = self.fetch(&notice.url, notice.size, &mut |piece| {
            hasher.update(piece);
            file.write_all(piece).map_err(|e| e.to_string())
        });
        let finished = fetched.and_then(|()| file.sync_all().map_err(AppError::from)).and_then(|()| {
            let size = std::fs::metadata(to)?.len();
            if size == notice.size && hasher.finalize().as_slice() == notice.sha256 {
                Ok(())
            } else {
                Err(AppError::Update(update::UpdateError::Mismatch.to_string()))
            }
        });
        if finished.is_err() {
            let _ = std::fs::remove_file(to);
        }
        finished
    }

    /// The runtime everything asynchronous runs on, for the app to run its own tasks beside it.
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        self.runtime.handle()
    }

    fn start_engine(&self, db: Database, account: Account) -> Result<NiixEngine, AppError> {
        let seed = Zeroizing::new(account.onion_key().to_bytes());
        let tor = self.dir.join("tor");
        let transport = self.runtime.block_on(TorTransport::start(&tor.join("state"), &tor.join("cache"), &seed))?;
        let blobs = BlobStore::new(&self.dir.join(FILES_DIR))?;
        let engine = Engine::new(db, account, transport, blobs);
        let _inside = self.runtime.enter();
        engine.start();
        let sweeper = engine.clone();
        let mut stopped = sweeper.stopped();
        self.runtime.spawn(async move {
            loop {
                let _ = sweeper.purge_expired();
                tokio::select! {
                    () = tokio::time::sleep(EXPIRY_SWEEP) => {}
                    _ = stopped.changed() => return,
                }
            }
        });
        // A wipe from afar: erased at once, whatever the screens are doing.
        let (dir, slot) = (self.dir.clone(), Arc::clone(&self.open));
        let mut events = engine.events();
        let mut stopped = engine.stopped();
        self.runtime.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Ok(niix_core::engine::Event::WipeRequested) => {
                            if let Some(open) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
                                open.engine.shutdown();
                            }
                            let _ = erase_files(&dir, true);
                            return;
                        }
                        Err(RecvError::Closed) => return,
                        _ => {}
                    },
                    _ = stopped.changed() => return,
                }
            }
        });
        let keeper = engine.clone();
        let mut stopped = keeper.stopped();
        let (dir, secret) = (self.dir.clone(), self.device_secret.clone());
        self.runtime.spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(LOCKED_REFRESH) => {}
                    _ = stopped.changed() => return,
                }
                write_locked_state(&dir, &secret, &keeper);
                mark_used(&dir);
            }
        });
        Ok(engine)
    }

    /// Writes down what receiving while locked needs, while open; or deletes it if it isn't
    /// wanted.
    fn save_locked_state(&self) {
        if let Some(engine) = self.engine() {
            self.write_locked_state(&engine);
        }
    }

    fn write_locked_state(&self, engine: &NiixEngine) {
        write_locked_state(&self.dir, &self.device_secret, engine);
    }

    /// Starts receiving while locked, if this device has a passcode, wants it, and is locked.
    fn start_locked(&self) {
        if self.lock().is_some() || !self.has_passcode() || self.prefs().disconnect_when_locked {
            return;
        }
        let key = locked_key(&self.device_secret);
        let Ok(Some(state)) = LockedState::load(&self.dir, &key) else { return };
        let mut slot = self.locked_slot();
        if slot.is_some() {
            return;
        }
        let service: Arc<Mutex<Option<Service>>> = Arc::new(Mutex::new(None));
        let holder = Arc::clone(&service);
        let (dir, signals) = (self.dir.clone(), self.signals.clone());
        let starting = self.runtime.spawn(async move {
            let tor = dir.join("tor");
            let mut pause = LOCKED_RETRY_FIRST;
            loop {
                match TorTransport::start(&tor.join("state"), &tor.join("cache"), &state.onion_seed).await {
                    Ok(transport) => {
                        let running = LockedService::new(transport, state, &dir, &key, signals);
                        running.start();
                        *holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(running);
                        return;
                    }
                    Err(_) => {
                        tokio::time::sleep(pause).await;
                        pause = pause.saturating_mul(2).min(LOCKED_RETRY_MOST);
                    }
                }
            }
        });
        *slot = Some(Locked { starting, service });
    }

    /// Stops receiving while locked. Returns where it had got to on each relay.
    fn stop_locked(&self) -> std::collections::HashMap<String, u64> {
        stop_locked_in(&self.locked)
    }

    fn locked_slot(&self) -> std::sync::MutexGuard<'_, Option<Locked>> {
        self.locked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read_vault(&self) -> Result<Option<Vault>, AppError> {
        match std::fs::read(self.dir.join(VAULT_FILE)) {
            Ok(bytes) => Ok(Some(Vault::from_bytes(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(open) = self.lock().take() {
            self.write_locked_state(&open.engine);
            open.engine.shutdown();
        }
        self.stop_locked();
    }
}

/// The private flag that says a duress passcode is set.
const DURESS_FLAG: &str = "duress";

/// Stops the locked service in `slot`, if it runs. Returns where it had got to on each relay.
fn stop_locked_in(slot: &Mutex<Option<Locked>>) -> std::collections::HashMap<String, u64> {
    let Some(locked) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() else {
        return std::collections::HashMap::new();
    };
    locked.starting.abort();
    let service = locked.service.lock().unwrap_or_else(PoisonError::into_inner).take();
    service
        .map(|service| {
            service.shutdown();
            service.caught_up()
        })
        .unwrap_or_default()
}

/// Deletes everything in `dir` that is NiiX's. The vault first: without it the rest is
/// unreadable even if deleting stops half-way.
fn erase_files(dir: &Path, prefs: bool) -> Result<(), AppError> {
    for file in [VAULT_FILE, DB_FILE, "niix.db-wal", "niix.db-shm"] {
        remove_file(&dir.join(file))?;
    }
    LockedState::delete(dir)?;
    LockedInbox::delete(dir)?;
    throttle::succeeded(dir)?;
    for file in [duress::DURESS_FILE, USED_FILE] {
        remove_file(&dir.join(file))?;
    }
    niix_tor::remove_tor_directory(&dir.join(FILES_DIR))?;
    niix_tor::remove_tor_directory(&dir.join(RESTORE_DIR))?;
    niix_tor::remove_tor_directory(&dir.join("tor"))?;
    if prefs {
        remove_file(&dir.join(prefs::PREFS_FILE))?;
    }
    Ok(())
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Notes that NiiX is in use now.
fn mark_used(dir: &Path) {
    let _ = write_private(&dir.join(USED_FILE), now_secs().to_string().as_bytes());
}

/// True if "wipe if not used" is on, and NiiX was last open longer ago than it allows.
fn unused_too_long(dir: &Path) -> bool {
    let hours = prefs::Prefs::load(dir).wipe_after_hours;
    if hours == 0 || !dir.join(VAULT_FILE).exists() {
        return false;
    }
    let Some(used) = std::fs::read_to_string(dir.join(USED_FILE)).ok().and_then(|t| t.trim().parse::<u64>().ok())
    else {
        return false;
    };
    now_secs().saturating_sub(used) > u64::from(hours).saturating_mul(3600)
}

/// Writes down what receiving while locked needs, as the preferences say: nothing with
/// "disconnect when locked", and no ring keys if calls shouldn't ring while locked.
fn write_locked_state(dir: &Path, device_secret: &[u8; DEVICE_SECRET_LEN], engine: &NiixEngine) {
    let prefs = prefs::Prefs::load(dir);
    if prefs.disconnect_when_locked {
        let _ = LockedState::delete(dir);
    } else if let Ok(mut state) = engine.locked_state() {
        if !prefs.ring_when_locked {
            state.ring_keys.clear();
        }
        let _ = state.save(dir, &locked_key(device_secret));
    }
}

/// Deletes a database left by a setup that never finished: without a vault it can't be opened.
fn clear_database(dir: &Path) -> std::io::Result<()> {
    for file in [DB_FILE, "niix.db-wal", "niix.db-shm"] {
        remove_file(&dir.join(file))?;
    }
    Ok(())
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Writes a file that only this user can read, replacing any earlier one in a single step: a
/// crash leaves either the old file or the new, never half of one.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    if let Some(parent) = path.parent() {
        // So the rename itself survives a power cut.
        std::fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const FAST: KdfParams = KdfParams { memory_kib: 8 * 1024, passes: 1, lanes: 1 };

    #[test]
    fn create_lock_unlock_and_change_passcode() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
        assert_eq!(app.stage(), Stage::New);
        assert!(matches!(app.unlock(None), Err(AppError::WrongStage)));
        assert!(matches!(app.create("  ", None), Err(AppError::NameNeeded)));
        assert!(matches!(app.create("Sam", Some("123")), Err(AppError::PasscodeTooShort)));
        assert_eq!(app.stage(), Stage::New, "a failed setup leaves nothing behind");

        app.create("Sam", Some("first passcode")).unwrap();
        assert_eq!(app.stage(), Stage::Open);
        let engine = app.engine().unwrap();
        let address = engine.address();
        assert_eq!(engine.name().unwrap(), "Sam");
        assert!(!app.tor_progress().unwrap().ready);
        assert!(matches!(app.create("Again", None), Err(AppError::WrongStage)));
        drop(engine);

        app.lock_now();
        assert_eq!(app.stage(), Stage::Locked { passcode: true });
        assert!(app.engine().is_none());
        assert!(matches!(app.unlock(Some("wrong passcode")), Err(AppError::WrongPasscode)));
        assert!(matches!(app.unlock(None), Err(AppError::WrongPasscode)));
        app.unlock(Some("first passcode")).unwrap();
        assert_eq!(app.engine().unwrap().address(), address);

        app.set_passcode(Some("second passcode")).unwrap();
        app.lock_now();
        assert!(matches!(app.unlock(Some("first passcode")), Err(AppError::WrongPasscode)));
        app.unlock(Some("second passcode")).unwrap();
        app.set_passcode(None).unwrap();
        app.lock_now();
        assert_eq!(app.stage(), Stage::Locked { passcode: false });
        app.unlock(None).unwrap();
        assert_eq!(app.engine().unwrap().name().unwrap(), "Sam");
    }

    #[test]
    fn receiving_while_locked_follows_the_passcode_and_the_preference() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
        app.create("Sam", Some("a passcode")).unwrap();
        assert!(dir.path().join(niix_core::locked::STATE_FILE).exists(), "written as soon as it is open");
        app.lock_now();
        assert!(app.receiving_while_locked());
        let key = locked_key(&[1; 32]);
        let state = LockedState::load(dir.path(), &key).unwrap().unwrap();
        assert_eq!(state.relays.len(), niix_core::nostr::DEFAULT_RELAYS.len());
        // Another device's secret can't open it.
        assert!(LockedState::load(dir.path(), &locked_key(&[2; 32])).is_err());
        // A wrong passcode doesn't take the device off the network.
        assert!(matches!(app.unlock(Some("wrong passcode")), Err(AppError::WrongPasscode)));
        assert!(app.receiving_while_locked());
        app.unlock(Some("a passcode")).unwrap();
        assert!(!app.receiving_while_locked());

        app.set_prefs(&prefs::Prefs { disconnect_when_locked: true, ..app.prefs() }).unwrap();
        assert!(!dir.path().join(niix_core::locked::STATE_FILE).exists());
        app.lock_now();
        assert!(!app.receiving_while_locked());
        assert!(!dir.path().join(niix_core::locked::STATE_FILE).exists());
        app.unlock(Some("a passcode")).unwrap();
        app.set_prefs(&prefs::Prefs { disconnect_when_locked: false, ..app.prefs() }).unwrap();
        assert!(dir.path().join(niix_core::locked::STATE_FILE).exists());
        app.lock_now();
        assert!(app.receiving_while_locked());
        app.wipe().unwrap();
        assert!(!app.receiving_while_locked());
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "nothing is left on disk");
    }

    #[test]
    fn a_backup_restores_the_account_on_another_device() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let file = elsewhere.path().join("niix.backup");
        let address = {
            let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
            app.create("Sam", Some("a passcode")).unwrap();
            assert!(matches!(app.backup("too short", &file), Err(AppError::PassphraseTooShort)));
            app.backup("a long enough passphrase", &file).unwrap();
            app.engine().unwrap().address()
        };
        let other = tempfile::tempdir().unwrap();
        let app = App::with_kdf(other.path(), [2; 32], FAST).unwrap();
        assert!(matches!(app.restore("the wrong passphrase", &file, None), Err(AppError::WrongPassphrase)));
        assert_eq!(app.stage(), Stage::New, "nothing changed");
        app.restore("a long enough passphrase", &file, Some("new passcode")).unwrap();
        let engine = app.engine().unwrap();
        assert_eq!((engine.address(), engine.name().unwrap()), (address, "Sam".to_owned()));
        assert!(!other.path().join(RESTORE_DIR).exists());
        drop(engine);
        app.lock_now();
        app.unlock(Some("new passcode")).unwrap();
        assert!(matches!(app.restore("a long enough passphrase", &file, None), Err(AppError::WrongStage)));
    }

    #[test]
    fn the_duress_passcode_erases_everything_and_opens_a_new_account() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
        app.create("Sam", Some("the real one")).unwrap();
        let address = app.engine().unwrap().address();
        assert!(dir.path().join(duress::DURESS_FILE).exists(), "there whether set or not");
        assert!(!app.has_duress());
        assert!(matches!(app.set_duress(Some(("the real one", "Alex"))), Err(AppError::DuressIsPasscode)));
        app.set_duress(Some(("under duress", "Alex"))).unwrap();
        assert!(app.has_duress());
        app.lock_now();
        assert!(matches!(app.unlock(Some("something else")), Err(AppError::WrongPasscode)));
        app.unlock(Some("under duress")).unwrap();
        let engine = app.engine().unwrap();
        assert_ne!(engine.address(), address, "a new account");
        assert_eq!(engine.name().unwrap(), "Alex");
        assert!(!app.has_duress());
        drop(engine);
        app.lock_now();
        assert!(matches!(app.unlock(Some("the real one")), Err(AppError::WrongPasscode)), "the old one is gone");
        app.unlock(Some("under duress")).unwrap();
    }

    #[test]
    fn an_unused_device_is_erased() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
        app.create("Sam", Some("a passcode")).unwrap();
        app.set_prefs(&prefs::Prefs { wipe_after_hours: 3, ..app.prefs() }).unwrap();
        app.lock_now();
        assert!(!unused_too_long(dir.path()));
        write_private(&dir.path().join(USED_FILE), now_secs().saturating_sub(4 * 3600).to_string().as_bytes()).unwrap();
        assert!(unused_too_long(dir.path()));
        app.unlock(Some("a passcode")).unwrap();
        assert_eq!(app.stage(), Stage::New);
    }

    #[test]
    fn data_is_bound_to_the_device_and_wipe_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        {
            let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
            app.create("Sam", None).unwrap();
        }
        // The same files with another device's secret don't open.
        let elsewhere = App::with_kdf(dir.path(), [2; 32], FAST).unwrap();
        assert_eq!(elsewhere.stage(), Stage::Locked { passcode: false });
        assert!(matches!(elsewhere.unlock(None), Err(AppError::WrongPasscode)));
        drop(elsewhere);

        let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
        app.unlock(None).unwrap();
        app.wipe().unwrap();
        assert_eq!(app.stage(), Stage::New);
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "nothing is left on disk");
        app.create("Someone new", None).unwrap();
    }

    #[test]
    fn a_device_set_up_for_linking_waits_and_stays_waiting_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
            app.create_linked(Some("a passcode")).unwrap();
            let engine = app.engine().unwrap();
            assert_eq!(engine.standing(), niix_core::devices::Standing::Waiting);
            assert!(engine.link_code().unwrap().is_some());
            assert!(matches!(app.create_linked(None), Err(AppError::WrongStage)));
        }
        let app = App::with_kdf(dir.path(), [1; 32], FAST).unwrap();
        app.unlock(Some("a passcode")).unwrap();
        let engine = app.engine().unwrap();
        assert_eq!(engine.standing(), niix_core::devices::Standing::Waiting);
        assert_eq!(engine.link_code().unwrap().unwrap().address, engine.address());
    }
}
