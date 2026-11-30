//! 数据目录独占：同一个 `<data-dir>` 只允许一个宿主进程。
//!
//! 为什么要这层保险：运行时台账（`lumen-plugins/src/stats.rs`）和「页面动作待确认
//! 令牌」都活在进程内存里，0.47.0 的按天 flush 每 60 秒把增量 upsert 进
//! `plugin_stats_daily`。两个宿主指向同一个数据目录时 SQLite 不会写坏（WAL 兜着），
//! 但台账会双计、待确认令牌各看各的、插件目录扫描还会互相覆盖 `index.json`。
//!
//! 锁不用 `flock`：`flock` 在进程崩溃后由内核自动释放，可我们仍然需要读出「谁在跑、
//! 心跳停在哪」写进报错里；Windows 上也没有等价物。这里用 `create_new` 做原子抢占，
//! 再靠 pid（unix）或心跳（非 unix）判断原持有者是否还活着。
//!
//! 顺序约定：`AppConfig::resolve` 之后、`Store::open` 之前调用 [`InstanceLock::acquire`]，
//! 把 [`InstanceLock::heartbeat`] 交给已有的台账 flush 循环顺手 touch，退出时由 `Drop` 删锁。

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lumen_core::time::{now_iso, now_ms, parse_iso};
use serde_json::Value;

/// 锁文件名（位于数据目录根部）。
pub const LOCK_FILE: &str = "lumen.lock";

/// 允许并行的开关：设成真值后不退出，但自己的锁另存为 `lumen.lock.<pid>`。
pub const ENV_ALLOW_MULTI: &str = "LUMEN_ALLOW_MULTI";

/// 非 unix 上心跳超过这个窗口就认为持有者已经没了（Windows 查不到 pid）。
const HEARTBEAT_STALE_MS: i64 = 5 * 60 * 1000;

/// 刚 `create_new` 还没写完 JSON 的窗口：读不到有效内容时最多等这么久再判陈旧。
const CLAIM_RETRIES: usize = 10;
const CLAIM_RETRY_DELAY: Duration = Duration::from_millis(20);

/// 退出码：数据目录被别的宿主占着。1 已经给普通启动错误用了。
pub const EXIT_DATA_DIR_BUSY: u8 = 3;

/// 锁文件里记的东西（持久化形态，字段名与 JSON 一致）。
#[derive(Debug, Clone)]
struct LockRecord {
    pid: u32,
    instance: String,
    started_at: String,
    heartbeat_at: String,
    exe: String,
}

impl LockRecord {
    /// 本进程的锁内容。
    fn new() -> Self {
        let now = now_iso();
        Self {
            pid: std::process::id(),
            instance: random_instance_id(),
            started_at: now.clone(),
            heartbeat_at: now,
            exe: format!("lumen {}", lumen_api::VERSION),
        }
    }

    fn to_json(&self) -> String {
        serde_json::json!({
            "pid": self.pid,
            "instance": self.instance,
            "startedAt": self.started_at,
            "heartbeatAt": self.heartbeat_at,
            "exe": self.exe,
        })
        .to_string()
    }

    /// 解析锁文件；任何字段缺失/类型不对都返回 `None`（调用方按陈旧锁处理）。
    fn parse(text: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(text).ok()?;
        let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
        if pid == 0 {
            return None;
        }
        Some(Self {
            pid,
            instance: field(&value, "instance")?.to_string(),
            started_at: field(&value, "startedAt")?.to_string(),
            heartbeat_at: field(&value, "heartbeatAt")?.to_string(),
            exe: field(&value, "exe")?.to_string(),
        })
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// 12 位十六进制的实例标识。不引 rand：`RandomState` 自带进程级随机种子。
fn random_instance_id() -> String {
    use std::hash::{BuildHasher, Hasher};

    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    if let Ok(elapsed) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        hasher.write_u128(elapsed.as_nanos());
    }
    format!("{:012x}", hasher.finish() & 0x0000_ffff_ffff_ffff)
}

/// 抢到锁的进程持有这个值；`Drop` 时删自己那份锁文件。
pub struct InstanceLock {
    path: PathBuf,
    record: LockRecord,
    /// 与心跳共享的「已释放」状态：`Drop` 之后后台任务不能再把锁文件写回来。
    shared: Arc<Mutex<LockState>>,
}

/// `InstanceLock` 与 `Heartbeat` 之间的共享状态，只保护一件事：锁是否已经释放。
struct LockState {
    released: bool,
}

impl InstanceLock {
    /// 抢占 `<data_dir>/lumen.lock`。
    ///
    /// - 文件不存在：`create_new` 原子创建并写入内容；
    /// - 文件存在且持有者还活着：返回 [`AcquireError::Busy`]（除非设了
    ///   `LUMEN_ALLOW_MULTI`，那时改用 `lumen.lock.<pid>` 并存）；
    /// - 文件存在但持有者已死 / 内容坏掉：接管并打一行 warn。
    pub fn acquire(data_dir: &Path) -> Result<Self, AcquireError> {
        let lock_path = data_dir.join(LOCK_FILE);
        let record = LockRecord::new();
        let allow_multi = allow_multi();

        for attempt in 0..=CLAIM_RETRIES {
            // 第一步永远是原子抢占：两个进程同时走到这里只有一个能拿到 `create_new`。
            match std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let json = record.to_json();
                    if let Err(err) = file.write_all(json.as_bytes()) {
                        // 自己刚建的文件，写失败就收走，别留个空壳给下一个人。
                        drop(file);
                        let _ = std::fs::remove_file(&lock_path);
                        return Err(AcquireError::io(&lock_path, err));
                    }
                    tracing::debug!(
                        path = %lock_path.display(),
                        instance = %record.instance,
                        "已取得数据目录锁"
                    );
                    return Ok(Self::guard(lock_path, record));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(AcquireError::io(&lock_path, err)),
            }

            match read_record(&lock_path) {
                Snapshot::Record(held) if holder_alive(&held) => {
                    if allow_multi {
                        return Self::claim_alongside(data_dir, record, &held);
                    }
                    return Err(AcquireError::Busy(Busy {
                        pid: held.pid,
                        started_at: held.started_at,
                        heartbeat_at: held.heartbeat_at,
                    }));
                }
                Snapshot::Record(held) => {
                    tracing::warn!(
                        "接管了 pid {} 留下的陈旧锁（心跳停在 {}）",
                        held.pid,
                        held.heartbeat_at
                    );
                    return Self::take_over(&lock_path, record);
                }
                // 文件刚被别人 create_new、内容还没落盘，或者持有者恰好在这一瞬退出。
                // 等一小会儿再看；重试耗尽还读不出东西才判陈旧，避免两个人同时接管。
                Snapshot::Missing | Snapshot::Corrupt => {
                    if attempt < CLAIM_RETRIES {
                        std::thread::sleep(CLAIM_RETRY_DELAY);
                    }
                }
            }
        }

        tracing::warn!(
            path = %lock_path.display(),
            "锁文件内容不完整，按陈旧锁接管"
        );
        Self::take_over(&lock_path, record)
    }

    /// 心跳句柄：只带路径和内容快照，不持有删除语义，可以安全地交给后台任务。
    pub fn heartbeat(&self) -> Heartbeat {
        Heartbeat {
            path: self.path.clone(),
            record: self.record.clone(),
            shared: Arc::clone(&self.shared),
        }
    }

    fn guard(path: PathBuf, record: LockRecord) -> Self {
        Self {
            path,
            record,
            shared: Arc::new(Mutex::new(LockState { released: false })),
        }
    }

    /// 覆盖一份陈旧锁（内容已经确认读不出“活着”的持有者）。
    fn take_over(path: &Path, record: LockRecord) -> Result<Self, AcquireError> {
        std::fs::write(path, record.to_json()).map_err(|err| AcquireError::io(path, err))?;
        tracing::debug!(path = %path.display(), "已接管数据目录锁");
        Ok(Self::guard(path.to_path_buf(), record))
    }

    /// `LUMEN_ALLOW_MULTI` 下与已有宿主并存：主锁归别人，自己另存一份。
    fn claim_alongside(
        data_dir: &Path,
        record: LockRecord,
        held: &LockRecord,
    ) -> Result<Self, AcquireError> {
        let path = data_dir.join(format!("{LOCK_FILE}.{}", record.pid));
        std::fs::write(&path, record.to_json()).map_err(|err| AcquireError::io(&path, err))?;
        tracing::warn!(
            "LUMEN_ALLOW_MULTI 已设置：数据目录已有宿主在跑（pid {}），本进程继续启动；\
             两个进程会各自记账、互相覆盖插件目录索引，台账数字会偏大",
            held.pid
        );
        Ok(Self::guard(path, record))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // 先置「已释放」再删文件：后台心跳拿到锁之后会重新检查这个标志，
        // 不会在我们删完之后又把锁文件写回来。
        {
            let mut state = self
                .shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.released = true;
        }
        // 只删自己那份。并行模式下 `lumen.lock` 是别人的，绝不能碰。
        match std::fs::remove_file(&self.path) {
            Ok(()) => tracing::debug!(path = %self.path.display(), "已释放数据目录锁"),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "释放数据目录锁失败（下次启动会按陈旧锁接管）"
            ),
        }
    }
}

/// 心跳：复用台账 flush 的 60 秒循环，把 `heartbeatAt` 刷新成当前时间。
#[derive(Clone)]
pub struct Heartbeat {
    path: PathBuf,
    record: LockRecord,
    shared: Arc<Mutex<LockState>>,
}

impl Heartbeat {
    /// 更新锁文件里的 `heartbeatAt`。写临时文件再 `rename`，读者不会看到半截 JSON。
    pub fn touch(&self) {
        let mut record = self.record.clone();
        record.heartbeat_at = now_iso();
        let json = record.to_json();
        // 与 `Drop` 互斥：要么这次心跳先落盘、锁随后被删；要么已经释放，直接跳过。
        let state = self
            .shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.released {
            return;
        }
        if let Err(err) = write_record_atomic(&self.path, &json) {
            tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "更新锁文件心跳失败"
            );
        }
    }
}

/// 同步写锁文件：先写同目录临时文件再 rename（同文件系统内原子替换）。
///
/// Windows 的 `rename` 不覆盖已存在的目标文件，那边退回直接写——读者侧有
/// [`CLAIM_RETRIES`] 的重试兜底，且非 unix 判定用的是 5 分钟心跳窗口，容忍度高。
fn write_record_atomic(path: &Path, json: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(LOCK_FILE);
    let tmp = path.with_file_name(format!("{name}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, json)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            // Windows 上 rename 不覆盖已存在的文件：退化成直接覆写。锁文件很小，
            // 读者读到半截会按 Corrupt 处理并重试，所以这里不做更复杂的原子替换。
            #[cfg(windows)]
            {
                let _ = err;
                std::fs::write(path, json)
            }
            #[cfg(not(windows))]
            {
                Err(err)
            }
        }
    }
}

/// 锁文件当前的样子。
enum Snapshot {
    /// 文件已经不在了（持有者刚退出、删掉了锁）。
    Missing,
    /// 读不出或解析失败（含刚创建还没写完）。
    Corrupt,
    Record(LockRecord),
}

fn read_record(path: &Path) -> Snapshot {
    match std::fs::read_to_string(path) {
        Ok(text) => match LockRecord::parse(&text) {
            Some(record) => Snapshot::Record(record),
            None => Snapshot::Corrupt,
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => Snapshot::Missing,
        // 读不了（权限之类）也当坏内容：接管时会再报一次真实的 IO 错误。
        Err(_) => Snapshot::Corrupt,
    }
}

/// 原持有者是否还活着。
fn holder_alive(record: &LockRecord) -> bool {
    #[cfg(unix)]
    {
        // 不引 libc：`/proc/<pid>` 在就是活着的。
        // 没有 /proc 的 unix（macOS）退回心跳，否则会把活锁全判成陈旧。
        if Path::new("/proc/self").exists() {
            return Path::new("/proc").join(record.pid.to_string()).exists();
        }
    }
    heartbeat_fresh(record)
}

/// 非 unix 的判活方式：心跳在 5 分钟内算活着（Windows 上没法可靠查 pid）。
fn heartbeat_fresh(record: &LockRecord) -> bool {
    parse_iso(&record.heartbeat_at)
        .map(|heartbeat| now_ms() - heartbeat.timestamp_millis() < HEARTBEAT_STALE_MS)
        .unwrap_or(false)
}

fn allow_multi() -> bool {
    match std::env::var(ENV_ALLOW_MULTI) {
        Ok(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

/// 已有宿主时占着锁文件的人做了哪些事，给报错文案用。
#[derive(Debug, Clone)]
pub struct Busy {
    pub pid: u32,
    pub started_at: String,
    pub heartbeat_at: String,
}

/// 抢锁失败：要么别人在跑，要么锁文件本身读写失败。
#[derive(Debug)]
pub enum AcquireError {
    Busy(Busy),
    Io { path: PathBuf, source: io::Error },
}

impl AcquireError {
    fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

impl fmt::Display for AcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(busy) => write!(f, "数据目录已有宿主在跑（pid {}）", busy.pid),
            Self::Io { path, source } => {
                write!(f, "读写锁文件 {} 失败：{source}", path.display())
            }
        }
    }
}

impl std::error::Error for AcquireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Busy(_) => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}

/// 已有的宿主占着数据目录时，给人看的三行说明（退出码 [`EXIT_DATA_DIR_BUSY`]）。
pub fn report_busy(busy: &Busy, data_dir: &Path) {
    eprintln!(
        "数据目录已有宿主在跑（pid {}，启动于 {}，最后心跳 {}）",
        busy.pid, busy.started_at, busy.heartbeat_at
    );
    eprintln!("数据目录：{}", data_dir.display());
    eprintln!(
        "确实要并行跑（比如只读排查），设 LUMEN_ALLOW_MULTI=1 再启动——但两个进程会各自记账，台账数字会偏大。"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// 环境变量是进程级的，测试之间必须串行，别依赖 `set_var` 的并发安全性。
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            let path = std::env::temp_dir().join(format!(
                "lumen-instance-{}-{tag}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn lock_path(&self) -> PathBuf {
            self.path.join(LOCK_FILE)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    /// 所有会读环境的用例都先拿这把锁，退出时保证变量被清掉。
    fn env_guard() -> MutexGuard<'static, ()> {
        ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct EnvSwitch {
        key: &'static str,
    }

    impl EnvSwitch {
        fn set(key: &'static str, value: &str) -> Self {
            std::env::set_var(key, value);
            Self { key }
        }
    }

    impl Drop for EnvSwitch {
        fn drop(&mut self) {
            std::env::remove_var(self.key);
        }
    }

    fn write_lock(dir: &TempDir, json: &str) {
        std::fs::write(dir.lock_path(), json).expect("write lock");
    }

    #[test]
    fn second_acquire_reports_busy() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("busy");
        let first = InstanceLock::acquire(&dir.path).expect("first acquire");

        let raw = std::fs::read_to_string(dir.lock_path()).expect("read lock");
        let parsed = LockRecord::parse(&raw).expect("lock json parses");
        assert_eq!(parsed.pid, std::process::id());
        assert_eq!(parsed.instance.len(), 12);

        match InstanceLock::acquire(&dir.path) {
            Err(AcquireError::Busy(busy)) => {
                assert_eq!(busy.pid, std::process::id());
                assert_eq!(busy.started_at, parsed.started_at);
            }
            Err(other) => panic!("expected busy, got {other:?}"),
            Ok(_) => panic!("expected busy, got a second lock"),
        }

        drop(first);
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn dead_pid_is_stale_and_taken_over() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("stale-pid");
        write_lock(
            &dir,
            r#"{"pid":999999,"instance":"deadbeefcafe","startedAt":"2020-01-01T00:00:00Z","heartbeatAt":"2020-01-01T00:00:00Z","exe":"lumen 0.0.0"}"#,
        );

        let lock = InstanceLock::acquire(&dir.path).expect("take over stale lock");
        let raw = std::fs::read_to_string(dir.lock_path()).expect("read lock");
        let parsed = LockRecord::parse(&raw).expect("lock json parses");
        assert_eq!(parsed.pid, std::process::id());
        assert_ne!(parsed.instance, "deadbeefcafe");

        drop(lock);
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn corrupt_lock_is_taken_over() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("corrupt");
        write_lock(&dir, "{ not json at all");

        let lock = InstanceLock::acquire(&dir.path).expect("take over corrupt lock");
        let parsed = LockRecord::parse(&std::fs::read_to_string(dir.lock_path()).unwrap())
            .expect("rewritten lock parses");
        assert_eq!(parsed.pid, std::process::id());

        drop(lock);
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn missing_field_is_stale() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("missing-field");
        // 少了 exe：按字段缺失处理，视为陈旧锁。
        write_lock(
            &dir,
            r#"{"pid":999999,"instance":"deadbeefcafe","startedAt":"2020-01-01T00:00:00Z","heartbeatAt":"2020-01-01T00:00:00Z"}"#,
        );

        let lock = InstanceLock::acquire(&dir.path).expect("take over incomplete lock");
        drop(lock);
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn allow_multi_uses_side_lock() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("multi");
        // 主锁由本进程自己持有：/proc/<pid> 一定在，算活着。
        let first = InstanceLock::acquire(&dir.path).expect("primary");
        let primary_raw = std::fs::read_to_string(dir.lock_path()).expect("read primary");

        let switch = EnvSwitch::set(ENV_ALLOW_MULTI, "1");
        let second = InstanceLock::acquire(&dir.path).expect("multi mode should coexist");

        let side = dir.path.join(format!("{LOCK_FILE}.{}", std::process::id()));
        assert!(side.exists(), "side lock should exist in multi mode");
        assert_eq!(
            std::fs::read_to_string(dir.lock_path()).unwrap(),
            primary_raw,
            "multi mode must not touch the primary lock"
        );

        drop(second);
        assert!(!side.exists(), "own side lock removed on drop");
        assert!(
            dir.lock_path().exists(),
            "primary lock belongs to someone else"
        );

        drop(switch);
        drop(first);
        assert!(!dir.lock_path().exists());
    }

    #[test]
    fn heartbeat_rewrites_timestamp() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("heartbeat");
        let lock = InstanceLock::acquire(&dir.path).expect("acquire");
        let before = LockRecord::parse(&std::fs::read_to_string(dir.lock_path()).unwrap()).unwrap();

        std::thread::sleep(Duration::from_millis(20));
        lock.heartbeat().touch();

        let after = LockRecord::parse(&std::fs::read_to_string(dir.lock_path()).unwrap()).unwrap();
        assert_eq!(after.pid, before.pid);
        assert_eq!(after.instance, before.instance);
        assert_eq!(after.started_at, before.started_at);
        assert_ne!(after.heartbeat_at, before.heartbeat_at);

        drop(lock);
        assert!(!dir.lock_path().exists());
    }
}
