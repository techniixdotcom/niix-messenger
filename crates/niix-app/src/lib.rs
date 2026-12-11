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

pub type NiixEngine = Engine<TorTransport>;

const VAULT_FILE: &str = "vault";
const DB_FILE: &str = "niix.db";
const DB_KEY_LABEL: &str = "database";
const FILES_DIR: &str = "files";
const EXPIRY_SWEEP: Duration = Duration::from_secs(15);
const RESTORE_DIR: &str = "restore";
const USED_FILE: &str = "used";
const UNUSED_CHECK: Duration = Duration::from_secs(60);
const WIPE_REACH: Duration = Duration::from_secs(15);
const LOCKED_REFRESH: Duration = Duration::from_secs(5 * 60);
const LOCKED_RETRY_FIRST: Duration = Duration::from_secs(5);
const LOCKED_RETRY_MOST: Duration = Duration::from_secs(5 * 60);
const ANSWER_AFTER_UNLOCK: Duration = Duration::from_secs(30);
const MAX_OVERWRITE: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    New,
    Locked { passcode: bool },
    Open,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Update(String),
    #[error("wrong passcode")]
    WrongPasscode,
    #[error("too many wrong passcodes; try again in {0} s")]
    Wait(u64),
    #[error("the passcode is too short")]
    PasscodeTooShort,
    #[error("not possible right now")]
    WrongStage,
    #[error("a name is needed")]
    NameNeeded,
    #[error("the stored data can't be opened: {0}")]
    Damaged(String),
    #[error("storage error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Tor(#[from] niix_tor::TorError),
    #[error("the passphrase is too short")]
    PassphraseTooShort,
    #[error("wrong passphrase")]
    WrongPassphrase,
    #[error("not a NiiX backup")]
    NotABackup,
    #[error("the backup is damaged")]
    BackupDamaged,
    #[error("the duress passcode is the passcode")]
    DuressIsPasscode,
}

#[derive(Debug, Clone)]
pub struct FoundUpdate {
    pub notice: update::Notice,
    pub prerelease: bool,
}

pub const DONATION_ADDRESS: &str =
    "47rUgJ3q7DvUTWDQQ2BteSRxLDkLutV78YziycFagKnP1S7wnT9T9R6fo5ti6zFh6BcLfxNYDJsGqJXq85GghUnRNSwXX19";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---- AppError ----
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

struct Locked {
    starting: tokio::task::JoinHandle<()>,
    service: Arc<Mutex<Option<Service>>>,
}

pub struct App {
    runtime: tokio::runtime::Runtime,
    dir: PathBuf,
    device_secret: Zeroizing<[u8; DEVICE_SECRET_LEN]>,
    kdf: KdfParams,
    open: Arc<Mutex<Option<Open>>>,
    locked: Arc<Mutex<Option<Locked>>>,
    signals: LockedSignals,
}

// ---- App ----
impl App {
    pub fn new(dir: &Path, device_secret: [u8; DEVICE_SECRET_LEN]) -> Result<Self, AppError> {
        let app = Self::with_kdf(dir, device_secret, KdfParams::DEFAULT)?;
        app.wipe_if_unused();
        app.start_locked();
        app.watch_unused();
        Ok(app)
    }

    pub fn with_kdf(dir: &Path, device_secret: [u8; DEVICE_SECRET_LEN], kdf: KdfParams) -> Result<Self, AppError> {
        std::fs::create_dir_all(dir)?;
        restrict_dir(dir)?;
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("niix").enable_all().build()?;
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

    pub fn is_open(&self) -> bool {
        self.lock().is_some()
    }

    pub fn stage(&self) -> Stage {
        if self.is_open() {
            return Stage::Open;
        }
        match self.read_vault() {
            Ok(Some(vault)) => Stage::Locked { passcode: vault.has_passcode() },
            Err(_) => Stage::Locked { passcode: true },
            Ok(None) => Stage::New,
        }
    }

    pub fn create(&self, name: &str, passcode: Option<&str>) -> Result<(), AppError> {
        if self.stage() != Stage::New {
            return Err(AppError::WrongStage);
        }
        if name.trim().is_empty() {
            return Err(AppError::NameNeeded);
        }
        let (vault, master, db, account) = self.new_account(passcode)?;
        self.finish_setup(db, account, &vault, master, Some(name))?;
        self.after_setup()
    }

    fn new_account(&self, passcode: Option<&str>) -> Result<(Vault, MasterKey, Database, Account), AppError> {
        let (vault, master) = Vault::create(passcode, &self.device_secret, self.kdf)?;
        clear_database(&self.dir)?;
        let (db, account) = (self.open_database(&master)?, Account::generate().map_err(damaged)?);
        account.save(&db).map_err(damaged)?;
        Ok((vault, master, db, account))
    }

    fn open_account(&self, master: &MasterKey) -> Result<(Database, Account), AppError> {
        let db = self.open_database(master)?;
        let account = Account::load(&db).map_err(damaged)?.ok_or_else(|| AppError::Damaged("no account".into()))?;
        Ok((db, account))
    }

    fn open_database(&self, master: &MasterKey) -> Result<Database, AppError> {
        Database::open(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL)).map_err(damaged)
    }

    fn fresh_staging(&self) -> Result<PathBuf, AppError> {
        let staging = self.dir.join(RESTORE_DIR);
        niix_tor::remove_tor_directory(&staging)?;
        std::fs::create_dir_all(&staging)?;
        restrict_dir(&staging)?;
        Ok(staging)
    }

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

    pub fn backup(&self, passphrase: &str, to: &Path) -> Result<(), AppError> {
        let engine = self.engine().ok_or(AppError::WrongStage)?;
        Ok(engine.backup(passphrase, self.kdf, to, &self.dir)?)
    }

    pub fn restore(&self, passphrase: &str, from: &Path, passcode: Option<&str>) -> Result<(), AppError> {
        if self.stage() != Stage::New {
            return Err(AppError::WrongStage);
        }
        let staging = self.fresh_staging()?;
        let restored = self.restore_from(passphrase, from, passcode, &staging);
        let cleaned = niix_tor::remove_tor_directory(&staging);
        restored?;
        cleaned?;
        self.after_setup()
    }

    pub fn replace_from_backup(&self, passphrase: &str, from: &Path, passcode: Option<&str>) -> Result<(), AppError> {
        let staging = self.fresh_staging()?;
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
        restored.export(&self.dir.join(DB_FILE), &master.derive(DB_KEY_LABEL)).map_err(damaged)?;
        drop(restored);
        let files = self.dir.join(FILES_DIR);
        std::fs::create_dir_all(&files)?;
        for entry in std::fs::read_dir(&unpacked.files)?.flatten() {
            std::fs::rename(entry.path(), files.join(entry.file_name()))?;
        }
        let (db, account) = self.open_account(&master)?;
        self.finish_setup(db, account, &vault, master, None)
    }

    pub fn create_linked(&self, passcode: Option<&str>) -> Result<(), AppError> {
        if self.stage() != Stage::New {
            return Err(AppError::WrongStage);
        }
        let (vault, master, db, account) = self.new_account(passcode)?;
        niix_core::devices::start_waiting(&db).map_err(damaged)?;
        self.finish_setup(db, account, &vault, master, None)?;
        self.after_setup()
    }

    pub fn unlock(&self, passcode: Option<&str>) -> Result<(), AppError> {
        if self.lock().is_some() {
            return Err(AppError::WrongStage);
        }
        if self.wipe_if_unused() {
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
        let (db, account) = self.open_account(&master)?;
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
        engine.adopt_caught_up(&caught_up);
        let inbox = LockedInbox::new(&self.dir, &locked_key(&self.device_secret));
        for deliver in engine.take_locked(inbox.take()) {
            let _ = inbox.push(&deliver);
        }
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

    pub fn lock_now(&self) {
        niix_core::diag::clear();
        let Some(open) = self.lock().take() else { return };
        self.write_locked_state(&open.engine);
        open.engine.shutdown();
        drop(open);
        self.start_locked();
    }

    pub fn arrived_while_locked(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.signals.arrived)
    }

    pub fn ringing_while_locked(&self) -> tokio::sync::watch::Receiver<bool> {
        self.signals.ringing.subscribe()
    }

    pub fn decline_locked_call(&self) {
        self.signals.decline.notify_waiters();
    }

    pub fn answer_next_call(&self) {
        if let Some(engine) = self.engine() {
            engine.answer_next_call(ANSWER_AFTER_UNLOCK);
        }
    }

    pub fn receiving_while_locked(&self) -> bool {
        self.locked_slot().is_some()
    }

    pub fn engine(&self) -> Option<NiixEngine> {
        self.lock().as_ref().map(|open| open.engine.clone())
    }

    pub fn tor_progress(&self) -> Option<Progress> {
        self.lock().as_ref().map(|open| open.engine.transport().progress())
    }

    pub fn passcode_wait(&self) -> u64 {
        throttle::remaining(&self.dir)
    }

    pub fn has_passcode(&self) -> bool {
        matches!(self.read_vault(), Ok(Some(vault)) if vault.has_passcode())
    }

    pub fn set_passcode(&self, new_passcode: Option<&str>) -> Result<(), AppError> {
        let open = self.lock();
        let open = open.as_ref().ok_or(AppError::WrongStage)?;
        let vault = Vault::rewrap(&open.master, new_passcode, &self.device_secret, self.kdf)?;
        write_private(&self.dir.join(VAULT_FILE), &vault.to_bytes())?;
        Ok(())
    }

    pub fn wipe(&self) -> Result<(), AppError> {
        self.erase(true)
    }

    pub fn wipe_everywhere(&self) -> Result<(), AppError> {
        if let Some(engine) = self.engine() {
            let _ = self.runtime.block_on(engine.wipe_own_devices(WIPE_REACH));
        }
        self.erase(true)
    }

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
        engine.set_private_flag(DURESS_FLAG, passcode.is_some()).map_err(damaged)
    }

    pub fn has_duress(&self) -> bool {
        self.engine().is_some_and(|e| e.private_flag(DURESS_FLAG))
    }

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

    fn erase(&self, prefs: bool) -> Result<(), AppError> {
        if let Some(open) = self.lock().take() {
            open.engine.shutdown();
        }
        self.stop_locked();
        erase_files(&self.dir, prefs)
    }

    fn after_setup(&self) -> Result<(), AppError> {
        duress::clear(&self.dir, &self.device_secret, self.kdf)?;
        mark_used(&self.dir);
        self.save_locked_state();
        Ok(())
    }

    pub fn wipe_if_unused(&self) -> bool {
        if self.lock().is_some() || !unused_too_long(&self.dir) {
            return false;
        }
        self.erase(true).is_ok()
    }

    fn watch_unused(&self) {
        let (dir, open, locked) = (self.dir.clone(), Arc::clone(&self.open), Arc::clone(&self.locked));
        self.runtime.spawn(async move {
            loop {
                tokio::time::sleep(UNUSED_CHECK).await;
                let is_open = open.lock().unwrap_or_else(PoisonError::into_inner).is_some();
                if !is_open && unused_too_long(&dir) {
                    if let Some(Locked { starting, service }) = take_locked(&locked) {
                        let _ = starting.await;
                        shut(&service);
                    }
                    let _ = erase_files(&dir, true);
                }
            }
        });
    }

    pub fn prefs(&self) -> prefs::Prefs {
        prefs::Prefs::load(&self.dir)
    }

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

    fn save_locked_state(&self) {
        if let Some(engine) = self.engine() {
            self.write_locked_state(&engine);
        }
    }

    fn write_locked_state(&self, engine: &NiixEngine) {
        write_locked_state(&self.dir, &self.device_secret, engine);
    }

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

    fn stop_locked(&self) -> std::collections::HashMap<String, u64> {
        let Some(Locked { starting, service }) = take_locked(&self.locked) else {
            return std::collections::HashMap::new();
        };
        if tokio::runtime::Handle::try_current().is_err() {
            let _ = self.runtime.block_on(starting);
        }
        shut(&service)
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

const DURESS_FLAG: &str = "duress";

fn take_locked(slot: &Mutex<Option<Locked>>) -> Option<Locked> {
    let locked = slot.lock().unwrap_or_else(PoisonError::into_inner).take()?;
    locked.starting.abort();
    Some(locked)
}

fn shut(service: &Mutex<Option<Service>>) -> std::collections::HashMap<String, u64> {
    let service = service.lock().unwrap_or_else(PoisonError::into_inner).take();
    service
        .map(|service| {
            service.shutdown();
            service.caught_up()
        })
        .unwrap_or_default()
}

fn overwrite(path: &Path) {
    use std::io::Write;
    let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else { return };
    let Ok(len) = usize::try_from(len.min(MAX_OVERWRITE)) else { return };
    let mut noise = vec![0u8; len];
    if niix_core::random::fill(&mut noise).is_err() {
        return;
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.write_all(&noise).and_then(|()| file.sync_all());
    }
}

fn erase_files(dir: &Path, prefs: bool) -> Result<(), AppError> {
    for file in [VAULT_FILE, duress::DURESS_FILE, niix_core::locked::STATE_FILE] {
        overwrite(&dir.join(file));
    }
    remove_file(&dir.join(VAULT_FILE))?;
    clear_database(dir)?;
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

fn damaged(e: impl std::fmt::Display) -> AppError {
    AppError::Damaged(e.to_string())
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn mark_used(dir: &Path) {
    let _ = write_private(&dir.join(USED_FILE), now_secs().to_string().as_bytes());
}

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

fn clear_database(dir: &Path) -> std::io::Result<()> {
    for file in [DB_FILE, "niix.db-wal", "niix.db-shm"] {
        remove_file(&dir.join(file))?;
    }
    Ok(())
}

pub(crate) fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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

// ---- Tests ----
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const FAST: KdfParams = KdfParams { memory_kib: 8 * 1024, passes: 1, lanes: 1 };

    #[test]
    fn sets_up_in_a_folder_reached_through_a_link() {
        let real = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        let user = links.path().join("0");
        std::os::unix::fs::symlink(real.path(), &user).unwrap();
        let dir = user.join("app.niix").join("files").join("niix");
        let app = App::with_kdf(&dir, [3; 32], FAST).unwrap();
        app.create("Sam", Some("12345678")).unwrap();
        assert_eq!(app.stage(), Stage::Open);
        app.lock_now();
        app.unlock(Some("12345678")).unwrap();
        assert_eq!(app.engine().unwrap().name().unwrap(), "Sam");
        app.lock_now();
    }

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
        assert!(LockedState::load(dir.path(), &locked_key(&[2; 32])).is_err());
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
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "nothing is left on disk: {left:?}");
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
