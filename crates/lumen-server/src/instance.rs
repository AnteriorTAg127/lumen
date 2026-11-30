//! 数据目录独占：同一个 `<data-dir>` 只允许一个宿主进程。
//!
//! 为什么要这层保险：运行时台账（`lumen-plugins/src/stats.rs`）和「页面动作待确认
//! 令牌」都活在进程内存里，0.47.0 的按天 flush 每 60 秒把增量 upsert 进
//! `plugin_stats_daily`。两个宿主指向同一个数据目录时 SQLite 不会写坏（WAL 兜着），
//! 但台账会双计、待确认令牌各看各的、插件目录扫描还会互相覆盖 `index.json`。
//!
//! 排他权按平台分两种：
//!
//! - **unix**：打开 `lumen.lock` 后打一把 `flock(LOCK_EX | LOCK_NB)`，**锁本身**才是
//!   排他权；`create_new` 这里只用来判断「文件是不是我刚建的」。内核在进程被 `kill -9`
//!   时自动放锁，所以「两个进程读到同一条陈旧记录、各自覆盖、两个都起来」那条窄竞态
//!   不存在了：能走到「读内容是陈旧」这一步，手里一定已经握着锁，写不写由自己说了算。
//! - **非 unix（Windows）**：没有 `flock` 对等物，仍然靠 `OpenOptions::create_new(true)`
//!   抢创建 + pid（unix）或 5 分钟心跳窗口判活。**那边的窄竞态还在**，`lumen.lock` 的
//!   内容也只能当参考。
//!
//! 锁文件内容不变，还是单行 JSON、键按字母序（`scripts/smoke.sh` 和运维都直接 `cat`
//! 它读 `pid` / `heartbeatAt`）：
//! `{"exe","heartbeatAt","instance","pid","startedAt"}`。所以 unix 上的心跳改成了
//! **原地覆写**（同一个 fd、长度不变的一次 `pwrite`），不能再「临时文件 + rename」——
//! rename 会把路径换成另一个 inode，而我们手里那把 flock 是钉在旧 inode 上的，等于
//! 把锁丢了。
//!
//! 顺序约定：`AppConfig::resolve` 之后、`Store::open` 之前调用 [`InstanceLock::acquire`]，
//! 把 [`InstanceLock::heartbeat`] 交给已有的台账 flush 循环顺手 touch，退出时由 `Drop`
//! 删锁并放锁。

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io;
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

/// 拿到排他权之后文件里却读不出有效记录（空文件、半截 JSON）时，最多再等这么久
/// 才判陈旧：给「不 flock 的旧版本二进制刚建完空文件、JSON 还没落盘」留一点时间。
const CLAIM_RETRIES: usize = 10;
const CLAIM_RETRY_DELAY: Duration = Duration::from_millis(20);

/// 拿不到 flock、锁文件内容又看着陈旧：说明另一个进程正在接管这把锁（它已经拿到
/// flock，正在改写内容）。等 10 × 30ms 再看，仍拿不到就按 Busy 退出。
const TAKEOVER_RETRIES: usize = 10;
const TAKEOVER_RETRY_DELAY: Duration = Duration::from_millis(30);

/// 退出码：数据目录被别的宿主占着。1 已经给普通启动错误用了。
pub const EXIT_DATA_DIR_BUSY: u8 = 3;

/// `flock(2)` 的最小绑定。
///
/// 不引 libc / rustix：`libc` 虽然已经在依赖树里（别的 crate 拉进来的传递依赖），但要在
/// 这里 `use libc` 就得把它写进 `crates/lumen-server/Cargo.toml`；我们只需要一个系统
/// 调用和两个常量，手写六行绑定比加一条依赖（外加交叉编译时的 libc 版本面）划算。
#[cfg(unix)]
mod sys {
    use std::io;
    use std::os::unix::io::RawFd;

    extern "C" {
        fn flock(fd: RawFd, operation: i32) -> i32;
    }

    /// 排他锁。Linux / macOS / BSD 上取值一致。
    const LOCK_EX: i32 = 2;
    /// 不阻塞：拿不到立刻返回 EWOULDBLOCK。
    const LOCK_NB: i32 = 4;

    /// 试着拿排他锁：`Ok(true)` 拿到了，`Ok(false)` 别人持着。
    ///
    /// 不做超时重试——重试策略在调用方（[`super::InstanceLock::acquire`]），那里才知道
    /// 「等一等」是不是有意义。
    pub fn try_lock_exclusive(fd: RawFd) -> io::Result<bool> {
        loop {
            // SAFETY: `fd` 来自调用方活着的 `File`，`flock` 只碰内核锁表，不读写用户内存。
            let rc = unsafe { flock(fd, LOCK_EX | LOCK_NB) };
            if rc == 0 {
                return Ok(true);
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                // EWOULDBLOCK / EAGAIN：锁在别人手里。
                io::ErrorKind::WouldBlock => return Ok(false),
                // EINTR：被信号打断，重来。
                io::ErrorKind::Interrupted => continue,
                _ => return Err(err),
            }
        }
    }
}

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

/// 一次抢占尝试的结果。
enum Attempt {
    /// 排他权到手了，后面读写锁文件都是安全的。
    Locked(Claim),
    /// 排他权在别人手里：要么 flock 被占，要么路径在我们眼前被换掉。
    Contended,
}

/// 「排他权在我手里」的凭据。
///
/// unix：持着 `flock(LOCK_EX)` 的 fd，进程活多久它就握多久；非 unix：只是一条路径
/// （排他由 `create_new` 创建成功本身提供，句柄写完第一条记录就关——Windows 上握着
/// 写句柄会挡住别人打开/替换这个文件）。
struct Claim {
    path: PathBuf,
    /// 这个文件是不是本次 `create_new` 新建出来的（决定要不要等内容落盘）。
    fresh: bool,
    #[cfg(unix)]
    file: File,
}

/// 抢占一次。unix：`flock(LOCK_EX|LOCK_NB)` + inode 复核；非 unix：`create_new`。
#[cfg(unix)]
fn open_claim(path: &Path) -> Result<Attempt, AcquireError> {
    use std::os::unix::io::AsRawFd;

    for _ in 0..=CLAIM_RETRIES {
        // 先试 `create_new`：能建就是第一次启动，文件里不可能有别人的记录，省掉等下文的
        // 200ms。已存在就普通打开，排他交给紧随其后的 flock——`create_new` 在这里只是
        // 一个「是不是我建的」探针，不再是排他手段。
        let (file, fresh) = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(file) => (file, true),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .map_err(|err| AcquireError::io(path, err))?;
                (file, false)
            }
            Err(err) => return Err(AcquireError::io(path, err)),
        };

        if !sys::try_lock_exclusive(file.as_raw_fd()).map_err(|err| AcquireError::io(path, err))? {
            return Ok(Attempt::Contended);
        }

        // 复核 inode：并发的 `Drop` 可能在我们 flock 之前把路径换成新文件，那我们锁住的
        // 就是一个已经没人认领的旧 inode（另一个进程随后能对新文件 flock 成功）。不值得
        // 为这个窗口加锁，重开一次就好。
        if !same_file(&file, path) {
            std::thread::sleep(CLAIM_RETRY_DELAY);
            continue;
        }

        return Ok(Attempt::Locked(Claim {
            path: path.to_path_buf(),
            fresh,
            file,
        }));
    }

    // 路径被反复换掉：说明有别的进程正在这个目录上快速进出，让下一轮 acquire 去判。
    Ok(Attempt::Contended)
}

/// 非 unix：排他权就是「文件是我 `create_new` 出来的」。
#[cfg(not(unix))]
fn open_claim(path: &Path) -> Result<Attempt, AcquireError> {
    match OpenOptions::new().create_new(true).write(true).open(path) {
        Ok(file) => {
            // 不长期持有：Windows 上握着写句柄会挡住别人读取/替换这个文件。
            drop(file);
            Ok(Attempt::Locked(Claim {
                path: path.to_path_buf(),
                fresh: true,
            }))
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(Attempt::Contended),
        Err(err) => Err(AcquireError::io(path, err)),
    }
}

/// 非 unix：删掉现有锁文件再 `create_new` 一次，抢到就返回新 claim。
///
/// 两个进程同时判「陈旧」时只有一个能把文件删掉并重建成功，另一个回到
/// `Contended` 走等待；这就是没有 `flock` 时能做到的最小保证。
#[cfg(not(unix))]
fn try_takeover(path: &Path) -> Result<Option<Claim>, AcquireError> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        // 别人刚好删掉了、或者我们没权限：交给外层按 Contended 继续等。
        Err(_) => return Ok(None),
    }
    match open_claim(path)? {
        Attempt::Locked(claim) => Ok(Some(claim)),
        Attempt::Contended => Ok(None),
    }
}

/// 这个 fd 指向的 inode 是否就是路径当前指向的那个。
#[cfg(unix)]
fn same_file(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let Ok(opened) = file.metadata() else {
        return false;
    };
    match std::fs::metadata(path) {
        Ok(current) => opened.dev() == current.dev() && opened.ino() == current.ino(),
        Err(_) => false,
    }
}

impl Claim {
    /// 持锁状态下读锁文件。
    fn read(&self) -> Snapshot {
        read_record(&self.path)
    }

    /// 持锁状态下读锁文件，内容读不出有效记录时先给写盘一点时间。
    ///
    /// 需要等的只有两种情况：不 flock 的旧版本二进制刚建完空文件，或者上一次写入被
    /// `kill -9` 撕成半截。我们自己 `create_new` 出来的空文件不必等——那里面不可能有
    /// 别人的东西。
    fn read_settled(&self) -> Snapshot {
        let mut snapshot = self.read();
        if self.fresh || snapshot.is_record() {
            return snapshot;
        }
        for _ in 0..CLAIM_RETRIES {
            std::thread::sleep(CLAIM_RETRY_DELAY);
            snapshot = self.read();
            if snapshot.is_record() {
                return snapshot;
            }
        }
        snapshot
    }

    /// 写自己的记录。调用前提：排他权已经在自己手里。
    fn write(&self, json: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            write_in_place(&self.file, json)
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&self.path, json)
        }
    }

    /// 把锁文件写成我们这条记录，交出 [`InstanceLock`]。
    fn finish(self, record: LockRecord, note: &str) -> Result<InstanceLock, AcquireError> {
        let json = record.to_json();
        if let Err(err) = self.write(&json) {
            // 自己刚建的文件，写失败就收走，别留个空壳给下一个人。
            if self.fresh {
                let _ = std::fs::remove_file(&self.path);
            }
            return Err(AcquireError::io(&self.path, err));
        }
        tracing::debug!(
            path = %self.path.display(),
            instance = %record.instance,
            "{}",
            note
        );
        let (path, handle) = self.into_parts();
        Ok(InstanceLock::guard(path, record, handle))
    }

    /// 路径现在是否仍指向我们锁住的那个文件（被删掉、被换成新 inode 都不算）。
    #[cfg(unix)]
    fn still_linked(&self) -> bool {
        same_file(&self.file, &self.path)
    }

    /// 非 unix 上没有 inode 概念，排他权本来就靠「文件名是我建出来的」，无需复核。
    #[cfg(not(unix))]
    fn still_linked(&self) -> bool {
        true
    }

    /// 拆成「锁文件路径 + 持锁句柄」，交给 [`InstanceLock`] 长期持有。
    fn into_parts(self) -> (PathBuf, Option<Arc<File>>) {
        #[cfg(unix)]
        let handle = Some(Arc::new(self.file));
        #[cfg(not(unix))]
        let handle = None;
        (self.path, handle)
    }
}

/// 抢到锁的进程持有这个值；`Drop` 时先删文件、再放锁。
pub struct InstanceLock {
    path: PathBuf,
    record: LockRecord,
    /// 与心跳共享的「已释放」状态：`Drop` 之后后台任务不能再把锁文件写回来。
    shared: Arc<Mutex<LockState>>,
}

/// `InstanceLock` 与 `Heartbeat` 之间的共享状态。
struct LockState {
    /// 锁是否已经释放（`Drop` 之后后台心跳必须停手）。
    released: bool,
    /// unix：持锁 fd。心跳用它原地覆写；`Drop` 里先删文件、再让它落地（关闭 = 放锁）。
    /// 非 unix：恒为 `None`。
    handle: Option<Arc<File>>,
}

impl InstanceLock {
    /// 抢占 `<data_dir>/lumen.lock`。
    ///
    /// - unix：拿到 `flock(LOCK_EX|LOCK_NB)` 之后才读内容、判活、覆盖；
    /// - 持有者还活着：返回 [`AcquireError::Busy`]（除非设了 `LUMEN_ALLOW_MULTI`，那时
    ///   改用 `lumen.lock.<pid>` 并存）；
    /// - 持有者已死 / 内容坏掉：接管并打一行 warn；
    /// - 拿不到锁但内容看着陈旧：另一个进程正在接管，等 10 × 30ms，仍拿不到就 Busy。
    pub fn acquire(data_dir: &Path) -> Result<Self, AcquireError> {
        let lock_path = data_dir.join(LOCK_FILE);
        let record = LockRecord::new();
        let allow_multi = allow_multi();
        let mut waits = 0usize;

        loop {
            let claim = match open_claim(&lock_path)? {
                Attempt::Locked(claim) => claim,
                Attempt::Contended => {
                    // 排他权不在我们手里：这里只读不写。内容读出来是活着的人 → 直接报
                    // Busy；内容陈旧/读不全 → 对方正在接管，等一等再看。
                    let observed = read_record(&lock_path);
                    let held = match &observed {
                        Snapshot::Record(held) => Some(held),
                        _ => None,
                    };
                    if allow_multi {
                        return Self::claim_alongside(data_dir, record, held);
                    }
                    if let Some(held) = held {
                        if holder_alive(held) {
                            return Err(AcquireError::busy_holder(held));
                        }
                    }
                    // 非 unix（Windows）没有 flock：`Contended` 只表示「文件已经存在」，
                    // 不代表有人在持锁。陈旧/损坏/半截的记录在这里必须能接管，否则
                    // kill -9 之后那个数据目录就永远起不来了。接管手段是「删掉再
                    // create_new」——两个进程同时这么做时只有一个能 create_new 成功。
                    #[cfg(not(unix))]
                    {
                        if let Some(claim) = try_takeover(&lock_path)? {
                            let snapshot = claim.read_settled();
                            if !claim.still_linked() {
                                drop(claim);
                                continue;
                            }
                            return match snapshot {
                                Snapshot::Record(held) if holder_alive(&held) => {
                                    drop(claim);
                                    Err(AcquireError::busy_holder(&held))
                                }
                                Snapshot::Record(held) => {
                                    tracing::warn!("{}", takeover_note(&held));
                                    claim.finish(record, "已接管数据目录锁")
                                }
                                Snapshot::Missing | Snapshot::Corrupt => {
                                    claim.finish(record, "已取得数据目录锁")
                                }
                            };
                        }
                    }
                    if waits >= TAKEOVER_RETRIES {
                        return Err(AcquireError::busy_taking_over(&observed));
                    }
                    waits += 1;
                    std::thread::sleep(TAKEOVER_RETRY_DELAY);
                    continue;
                }
            };

            // 排他权到手：从现在起这份内容只由我们改。
            let snapshot = claim.read_settled();
            // 从拿到 flock 到真正下笔之间，路径仍可能被第三方换掉或删掉（混跑不 flock 的
            // 旧版本、或者人手动动文件）。那我们锁住的就不是 `lumen.lock` 了，写下去等于
            // 把锁挂在一个没人看的 inode 上——写之前再复核一次，不一致就重开重试。
            if !claim.still_linked() {
                let gone = matches!(snapshot, Snapshot::Missing | Snapshot::Corrupt);
                drop(claim);
                if waits >= CLAIM_RETRIES {
                    if gone {
                        return Err(AcquireError::busy_taking_over(&Snapshot::Missing));
                    }
                    return Err(AcquireError::busy_taking_over(&snapshot));
                }
                waits += 1;
                std::thread::sleep(CLAIM_RETRY_DELAY);
                continue;
            }

            match snapshot {
                // 记录里的 pid 还活着，我们却拿到了 flock：那是不 flock 的旧版本二进制
                // （或另一个绕过者）在跑。让位，别两个一起跑。
                Snapshot::Record(held) if holder_alive(&held) => {
                    drop(claim);
                    if allow_multi {
                        return Self::claim_alongside(data_dir, record, Some(&held));
                    }
                    return Err(AcquireError::busy_holder(&held));
                }
                Snapshot::Record(held) => {
                    tracing::warn!("{}", takeover_note(&held));
                    return claim.finish(record, "已接管数据目录锁");
                }
                // 刚建出来的空文件，或者上一次写到一半被 kill -9 撕了：没有活着的持有者
                // 可言，直接写自己的记录。
                Snapshot::Missing | Snapshot::Corrupt => {
                    return claim.finish(record, "已取得数据目录锁");
                }
            }
        }
    }

    /// 心跳句柄：只带路径和内容快照，不持有删除语义，可以安全地交给后台任务。
    pub fn heartbeat(&self) -> Heartbeat {
        Heartbeat {
            path: self.path.clone(),
            record: self.record.clone(),
            shared: Arc::clone(&self.shared),
        }
    }

    fn guard(path: PathBuf, record: LockRecord, handle: Option<Arc<File>>) -> Self {
        Self {
            path,
            record,
            shared: Arc::new(Mutex::new(LockState {
                released: false,
                handle,
            })),
        }
    }

    /// `LUMEN_ALLOW_MULTI` 下与已有宿主并存：主锁归别人，自己另存一份。
    ///
    /// `held` 是对方那条记录（读不出来时是 `None`，比如对方正在接管），只用来选文案。
    fn claim_alongside(
        data_dir: &Path,
        record: LockRecord,
        held: Option<&LockRecord>,
    ) -> Result<Self, AcquireError> {
        let path = data_dir.join(format!("{LOCK_FILE}.{}", record.pid));
        std::fs::write(&path, record.to_json()).map_err(|err| AcquireError::io(&path, err))?;
        match held {
            Some(held) => tracing::warn!(
                "LUMEN_ALLOW_MULTI 已设置：数据目录已有宿主在跑（pid {}），本进程继续启动；\
                 两个进程会各自记账、互相覆盖插件目录索引，台账数字会偏大",
                held.pid
            ),
            None => tracing::warn!(
                "LUMEN_ALLOW_MULTI 已设置：数据目录的锁被另一个进程握着（读不到持有者 pid），\
                 本进程继续启动；两个进程会各自记账、互相覆盖插件目录索引，台账数字会偏大"
            ),
        }
        // 旁路那份 `lumen.lock.<pid>` 不参与排他，不需要 flock。
        Ok(Self::guard(path, record, None))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // 先置「已释放」并把 fd 取出来（但先不关）：后台心跳拿到这把 mutex 之后会重新
        // 检查这个标志，不会在我们删完之后又把锁文件写回来。
        let handle = {
            let mut state = self
                .shared
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.released = true;
            state.handle.take()
        };
        // 顺序是「删文件 → 再关 fd（= 放 flock）」，不是反过来。先放锁再删的话：另一个
        // 进程会立刻 flock 成功，紧接着我们把文件 unlink 掉，它锁住的就变成一个没有名字
        // 的旧 inode，第三个进程建新文件又能拿到锁——两个都起来。反方向是安全的：删完
        // 之后别人只能 flock 一个新文件，而 [`open_claim`] 还会复核 inode。
        match std::fs::remove_file(&self.path) {
            Ok(()) => tracing::debug!(path = %self.path.display(), "已释放数据目录锁"),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "释放数据目录锁失败（下次启动会按陈旧锁接管）"
            ),
        }
        // 关了才真的放掉 flock；并行模式下这里是 `None`（我们本来就没拿主锁）。
        drop(handle);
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
    /// 更新锁文件里的 `heartbeatAt`。
    ///
    /// unix 上原地覆写持锁 fd（不允许 rename：那会换 inode，把 flock 弄丢）；非 unix 上
    /// 仍然写临时文件再 rename。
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
        if let Err(err) = write_record(&state, &self.path, &json) {
            tracing::warn!(
                path = %self.path.display(),
                error = %err,
                "更新锁文件心跳失败"
            );
        }
    }
}

/// 在持锁状态下覆写锁文件内容。
///
/// `heartbeatAt` 是定宽的 RFC3339（毫秒三位），心跳只改它，所以新旧长度一致 → 一次
/// `pwrite` 覆盖，没持锁的读者（`scripts/smoke.sh` 里的 `cat`）看到的是完整旧行或完整
/// 新行，不会读到半截 JSON。只有接管那一刻长度才会变，那时先写后截尾，中间那一瞬读者
/// 可能读到尾部残留——解析失败会按「内容还没写完」重试。
#[cfg(unix)]
fn write_record(state: &LockState, path: &Path, json: &str) -> io::Result<()> {
    match state.handle.as_deref() {
        Some(file) => write_in_place(file, json),
        // `LUMEN_ALLOW_MULTI` 的旁路锁（`lumen.lock.<pid>`）没持 flock，没有 inode 要
        // 牵挂，回到「临时文件 + rename」，读者一样看不到半截 JSON。
        None => write_path_atomic(path, json),
    }
}

/// 非 unix：没有 flock，心跳走「临时文件 + rename」原子替换。
#[cfg(not(unix))]
fn write_record(_state: &LockState, path: &Path, json: &str) -> io::Result<()> {
    write_path_atomic(path, json)
}

#[cfg(unix)]
fn write_in_place(file: &File, text: &str) -> io::Result<()> {
    use std::os::unix::fs::FileExt;

    let bytes = text.as_bytes();
    file.write_all_at(bytes, 0)?;
    if file.metadata()?.len() != bytes.len() as u64 {
        file.set_len(bytes.len() as u64)?;
    }
    Ok(())
}

/// 同步写锁文件：先写同目录临时文件再 `rename`（同文件系统内原子替换）。
///
/// unix 上只给「没持 flock 的旁路锁」用；非 unix 上这是心跳的正路。Windows 的 `rename`
/// 不覆盖已存在的目标文件，那边退化成「先删再 rename」，最后还不行就直接覆写。
fn write_path_atomic(path: &Path, json: &str) -> io::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(LOCK_FILE);
    let tmp = path.with_file_name(format!("{name}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, json)?;
    let mut result = std::fs::rename(&tmp, path);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
        result = std::fs::rename(&tmp, path);
    }
    match result {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            // 最后一条路：直接覆写。锁文件很小，读者读到半截会按 Corrupt 重试。
            std::fs::write(path, json).map_err(|_| err)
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

impl Snapshot {
    fn is_record(&self) -> bool {
        matches!(self, Self::Record(_))
    }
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

/// 接管陈旧锁时打的那行 warn（单测与运维都按「接管」这两个字认）。
fn takeover_note(held: &LockRecord) -> String {
    format!(
        "接管了 pid {} 留下的陈旧锁（心跳停在 {}）",
        held.pid, held.heartbeat_at
    )
}

/// 拿不到锁的原因，决定报错文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyReason {
    /// 锁被一个活着的宿主持着，而且读到了它的 pid。
    Holder,
    /// 锁被另一个进程握着，但文件内容已经陈旧/读不全：它在接管这把锁。
    TakingOver,
}

/// 抢锁失败时给报错文案用的现场。
#[derive(Debug, Clone)]
pub struct Busy {
    /// 读到的持有者 pid；`TakingOver` 下可能读不出内容（`None`）。
    pub pid: Option<u32>,
    pub started_at: String,
    pub heartbeat_at: String,
    pub reason: BusyReason,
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

    fn busy_holder(held: &LockRecord) -> Self {
        Self::Busy(Busy {
            pid: Some(held.pid),
            started_at: held.started_at.clone(),
            heartbeat_at: held.heartbeat_at.clone(),
            reason: BusyReason::Holder,
        })
    }

    fn busy_taking_over(observed: &Snapshot) -> Self {
        let (pid, started_at, heartbeat_at) = match observed {
            Snapshot::Record(held) => (
                Some(held.pid),
                held.started_at.clone(),
                held.heartbeat_at.clone(),
            ),
            Snapshot::Missing | Snapshot::Corrupt => (None, String::new(), String::new()),
        };
        Self::Busy(Busy {
            pid,
            started_at,
            heartbeat_at,
            reason: BusyReason::TakingOver,
        })
    }
}

impl fmt::Display for AcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(busy) => match busy.pid {
                Some(pid) => write!(f, "数据目录已有宿主在跑（pid {pid}）"),
                None => write!(f, "数据目录锁正被另一个进程接管"),
            },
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
    match busy.reason {
        BusyReason::Holder => {
            eprintln!(
                "数据目录已有宿主在跑（pid {}，启动于 {}，最后心跳 {}）",
                busy.pid.unwrap_or_default(),
                busy.started_at,
                busy.heartbeat_at
            );
            eprintln!("数据目录：{}", data_dir.display());
            eprintln!(
                "确实要并行跑（比如只读排查），设 LUMEN_ALLOW_MULTI=1 再启动——但两个进程会各自记账，台账数字会偏大。"
            );
        }
        BusyReason::TakingOver => {
            match busy.pid {
                Some(pid) => eprintln!(
                    "数据目录锁被 pid {pid} 的旧记录占着，但 flock 在另一个进程手里（它正在接管）"
                ),
                None => eprintln!("数据目录锁正被另一个进程接管（读不到持有者信息）"),
            }
            eprintln!("数据目录：{}", data_dir.display());
            eprintln!(
                "另一个进程正在接管这把锁，稍后重试；确实要并行跑就设 LUMEN_ALLOW_MULTI=1 再启动（两个进程会各自记账，台账数字会偏大）。"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::Barrier;
    use std::sync::MutexGuard;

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

    /// 抓 tracing 事件到内存，用来断言「接管」那行 warn 真的打了。
    ///
    /// 用 `tracing::subscriber::with_default` 装成线程级订阅者：不做全局初始化，不会和
    /// 别的用例抢 `set_global_default` 的那一次机会。
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Capture {
        fn text(&self) -> String {
            let bytes = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            String::from_utf8_lossy(&bytes).into_owned()
        }
    }

    impl io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn capture_tracing<T>(f: impl FnOnce() -> T) -> (T, String) {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let value = tracing::subscriber::with_default(subscriber, f);
        (value, capture.text())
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
                assert_eq!(busy.pid, Some(std::process::id()));
                assert_eq!(busy.reason, BusyReason::Holder);
                assert_eq!(busy.started_at, parsed.started_at);
            }
            Err(other) => panic!("expected busy, got {other:?}"),
            Ok(_) => panic!("expected busy, got a second lock"),
        }
        // 被拒的一方不许动文件（同一进程里也是：flock 是打开文件描述级别的）。
        assert_eq!(std::fs::read_to_string(dir.lock_path()).unwrap(), raw);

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
            r#"{"pid":4294967294,"instance":"deadbeefcafe","startedAt":"2020-01-01T00:00:00Z","heartbeatAt":"2020-01-01T00:00:00Z","exe":"lumen 0.0.0"}"#,
        );

        let (lock, log) = capture_tracing(|| InstanceLock::acquire(&dir.path));
        let lock = lock.expect("take over stale lock");
        assert!(
            log.contains("接管了 pid 4294967294 留下的陈旧锁"),
            "接管时要打 warn，实际：{log}"
        );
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
            r#"{"pid":4294967294,"instance":"deadbeefcafe","startedAt":"2020-01-01T00:00:00Z","heartbeatAt":"2020-01-01T00:00:00Z"}"#,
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

        // 旁路锁没持 flock，心跳走的是「临时文件 + rename」那条路——它必须照常工作，
        // 不能因为拿不到持锁 fd 就每 60 秒报一次「心跳失败」。
        let before = LockRecord::parse(&std::fs::read_to_string(&side).unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let (_, log) = capture_tracing(|| second.heartbeat().touch());
        assert!(
            !log.contains("更新锁文件心跳失败"),
            "旁路锁心跳失败会刷日志：{log}"
        );
        let after = LockRecord::parse(&std::fs::read_to_string(&side).unwrap()).unwrap();
        assert_eq!(after.pid, before.pid);
        assert_ne!(after.heartbeat_at, before.heartbeat_at);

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

    /// 锁文件的外部形态是契约：单行、键按字母序、心跳不改文件长度（原地覆写要靠它）。
    #[test]
    fn lock_file_shape_is_stable_across_heartbeat() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("shape");
        let lock = InstanceLock::acquire(&dir.path).expect("acquire");
        let len_before = std::fs::metadata(dir.lock_path()).unwrap().len();

        lock.heartbeat().touch();
        lock.heartbeat().touch();

        let raw = std::fs::read_to_string(dir.lock_path()).unwrap();
        assert!(!raw.contains('\n'), "锁文件必须是单行：{raw:?}");
        let value: Value = serde_json::from_str(&raw).expect("single line json");
        let keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["exe", "heartbeatAt", "instance", "pid", "startedAt"]);
        assert_eq!(
            std::fs::metadata(dir.lock_path()).unwrap().len(),
            len_before,
            "心跳只能原地覆写，不许改变长度"
        );

        drop(lock);
    }

    /// 两个线程同时抢：只有一个成功，另一个拿到 Busy，且赢家写的记录没被撕坏。
    ///
    /// 只在 unix 上钉：Windows 没有 `flock`，`Contended` 只表示「文件存在」，两个线程
    /// 同时判「陈旧」时都可能删掉重建（文档 §6 里那条已知窄竞态）。产品行为没被放宽，
    /// 只是这条断言在那儿本来就不成立，不该假装成立。
    #[cfg(unix)]
    #[test]
    fn concurrent_acquire_only_one_wins() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = Arc::new(TempDir::new("threads"));
        let barrier = Arc::new(Barrier::new(2));

        let mut handles = Vec::new();
        for _ in 0..2 {
            let dir = Arc::clone(&dir);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                InstanceLock::acquire(&dir.path)
            }));
        }
        let results: Vec<Result<InstanceLock, AcquireError>> = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread panicked"))
            .collect();

        let winners = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(winners, 1, "两个线程同时 acquire，只能有一个成功");
        {
            let loser = results
                .iter()
                .find(|result| result.is_err())
                .expect("应该有一个失败者");
            match loser {
                Err(AcquireError::Busy(busy)) => {
                    assert_eq!(busy.reason, BusyReason::Holder);
                    assert_eq!(busy.pid, Some(std::process::id()));
                }
                Err(other) => panic!("失败者应该是 Busy，实际：{other:?}"),
                Ok(_) => panic!("失败者不该拿到锁"),
            }
        }

        let parsed = LockRecord::parse(&std::fs::read_to_string(dir.lock_path()).unwrap())
            .expect("赢家的记录必须完整");
        assert_eq!(parsed.pid, std::process::id());

        drop(results);
        assert!(!dir.lock_path().exists(), "赢家 Drop 之后不留锁文件");
    }

    /// 非 unix：没有 flock，但「陈旧锁必须能被接管」不能因此丢掉——否则 `kill -9`
    /// 之后那个数据目录就再也起不来了。接管手段是删掉再 `create_new`。
    #[cfg(not(unix))]
    #[test]
    fn stale_lock_is_taken_over_without_flock() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("win-takeover");
        write_lock(
            &dir,
            r#"{"pid":4294967294,"instance":"deadbeefcafe","startedAt":"2020-01-01T00:00:00Z","heartbeatAt":"2020-01-01T00:00:00Z","exe":"lumen 0.0.0"}"#,
        );

        let lock = InstanceLock::acquire(&dir.path).expect("陈旧锁要能被接管");
        let parsed = LockRecord::parse(&std::fs::read_to_string(dir.lock_path()).unwrap())
            .expect("接管后写回的记录必须完整");
        assert_eq!(parsed.pid, std::process::id());
        assert_ne!(parsed.instance, "deadbeefcafe");

        drop(lock);
        assert!(!dir.lock_path().exists());
    }

    // ---- 真子进程：flock 是「打开文件描述」级别的，同进程再 acquire 一次拿不到锁，
    // ---- 但那是「同一个进程持两份」，模拟不了「持锁进程被 kill -9」，所以只能拉真进程。

    #[cfg(unix)]
    const CHILD_DIR_ENV: &str = "LUMEN_TEST_LOCK_CHILD_DIR";
    #[cfg(unix)]
    const CHILD_MARKER_ENV: &str = "LUMEN_TEST_LOCK_CHILD_MARKER";
    #[cfg(unix)]
    const CHILD_TEST: &str = "child_holds_lock_until_killed";

    /// 被 [`Holder::spawn`] 拉起的子进程：拿到锁 → 落标记 → 睡着等被杀。
    ///
    /// `#[ignore]`：正常 `cargo test` 不跑它，单独跑也没有意义。
    #[cfg(unix)]
    #[test]
    #[ignore = "由持锁子进程用例拉起执行"]
    fn child_holds_lock_until_killed() {
        let Ok(dir) = std::env::var(CHILD_DIR_ENV) else {
            return;
        };
        let marker = std::env::var(CHILD_MARKER_ENV).expect("marker path");
        // 父测试可能正好在 `EnvSwitch` 里设过并行开关，子进程不继承那个语义。
        std::env::remove_var(ENV_ALLOW_MULTI);
        let _lock = InstanceLock::acquire(Path::new(&dir)).expect("child acquire");
        std::fs::write(&marker, b"held").expect("write marker");
        // 上限 30 秒：父进程万一先挂掉，子进程也不会一直留在机器上。
        for _ in 0..300 {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(unix)]
    struct Holder {
        child: std::process::Child,
    }

    #[cfg(unix)]
    impl Holder {
        /// 拉起一个真的子进程去持锁，等它落好标记再返回。
        fn spawn(dir: &TempDir) -> Self {
            let marker = dir.path.join("holder.marker");
            let child = std::process::Command::new(std::env::current_exe().expect("test exe"))
                .args([CHILD_TEST, "--ignored", "--test-threads=1"])
                .env_remove(ENV_ALLOW_MULTI)
                .env(CHILD_DIR_ENV, &dir.path)
                .env(CHILD_MARKER_ENV, &marker)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn holder child");

            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !marker.exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "子进程 20 秒内没拿到锁（标记文件没出现）"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Self { child }
        }

        fn pid(&self) -> u32 {
            self.child.id()
        }

        /// `kill -9` 并回收。必须 reap：僵尸进程还留着 `/proc/<pid>`，会被判成「活着」。
        fn kill_hard(&mut self) {
            self.child.kill().expect("kill -9 holder");
            self.child.wait().expect("reap holder");
        }
    }

    #[cfg(unix)]
    impl Drop for Holder {
        fn drop(&mut self) {
            // 用例中途 panic 也要收走子进程，别在机器上留一个持锁进程。
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// 持锁进程还活着时，第二个 acquire 必须 Busy，且一个字都不许改锁文件。
    #[cfg(unix)]
    #[test]
    fn live_holder_blocks_second_acquire() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("live-holder");
        let mut holder = Holder::spawn(&dir);
        let before = std::fs::read(dir.lock_path()).expect("read holder lock");

        let (result, log) = capture_tracing(|| InstanceLock::acquire(&dir.path));
        match result {
            Err(AcquireError::Busy(busy)) => {
                assert_eq!(busy.pid, Some(holder.pid()), "要报出子进程的 pid");
                assert_eq!(busy.reason, BusyReason::Holder);
            }
            Err(other) => panic!("expected busy, got {other:?}"),
            Ok(_) => panic!("持锁进程还活着，第二个 acquire 不许成功"),
        }
        assert_eq!(
            std::fs::read(dir.lock_path()).unwrap(),
            before,
            "被拒的一方不许覆盖锁文件"
        );
        assert!(!log.contains("接管"), "被拒时不该打接管 warn：{log}");

        holder.kill_hard();
    }

    /// `kill -9` 掉持锁进程之后，新进程能接管，并且 warn 里有「接管」。
    #[cfg(unix)]
    #[test]
    fn killed_holder_is_taken_over() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("kill-nine");
        let mut holder = Holder::spawn(&dir);
        let holder_pid = holder.pid();
        holder.kill_hard();
        // kill -9 不会跑 Drop：锁文件还在，内容指向一个已经没了的 pid。
        assert!(dir.lock_path().exists(), "kill -9 不会删锁文件");

        let (result, log) = capture_tracing(|| InstanceLock::acquire(&dir.path));
        let lock = result.expect("持锁进程没了，新进程应该接管");
        assert!(
            log.contains(&format!("接管了 pid {holder_pid} 留下的陈旧锁")),
            "warn 里应该有接管字样，实际：{log}"
        );
        let parsed = LockRecord::parse(&std::fs::read_to_string(dir.lock_path()).unwrap())
            .expect("接管后的锁文件可解析");
        assert_eq!(parsed.pid, std::process::id());
        assert_ne!(parsed.pid, holder_pid);

        drop(lock);
        assert!(!dir.lock_path().exists());
    }

    /// flock 被占着、内容却看着陈旧 = 另一个进程正在接管：等 10 × 30ms 后按 Busy 退出，
    /// 绝不趁这个窗口把文件覆盖掉。
    #[cfg(unix)]
    #[test]
    fn stale_content_under_held_flock_waits_then_reports_taking_over() {
        let _env = env_guard();
        std::env::remove_var(ENV_ALLOW_MULTI);
        let dir = TempDir::new("taking-over");
        let mut holder = Holder::spawn(&dir);
        // 内容换成一条「pid 早就不在」的记录，但 flock 仍在子进程手里。
        write_lock(
            &dir,
            r#"{"pid":4294967294,"instance":"deadbeefcafe","startedAt":"2020-01-01T00:00:00Z","heartbeatAt":"2020-01-01T00:00:00Z","exe":"lumen 0.0.0"}"#,
        );
        let before = std::fs::read_to_string(dir.lock_path()).unwrap();

        let started = std::time::Instant::now();
        match InstanceLock::acquire(&dir.path) {
            Err(AcquireError::Busy(busy)) => {
                assert_eq!(busy.reason, BusyReason::TakingOver);
                assert_eq!(busy.pid, Some(4_294_967_294));
            }
            Err(other) => panic!("expected busy, got {other:?}"),
            Ok(_) => panic!("flock 还在别人手里，不许接管"),
        }
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "应该先等 10 × 30ms 再放弃，实际只等了 {:?}",
            started.elapsed()
        );
        assert_eq!(
            std::fs::read_to_string(dir.lock_path()).unwrap(),
            before,
            "等锁期间不许写文件"
        );

        holder.kill_hard();
    }
}
