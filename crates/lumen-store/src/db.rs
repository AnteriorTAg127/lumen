use std::path::{Path, PathBuf};
use std::sync::Arc;

use lumen_core::{Error, Result};
use parking_lot::Mutex;
use rusqlite::Connection;

/// SQLite 连接封装。所有阻塞操作都应通过 [`Store::call`] 执行。
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl Store {
    /// 打开（或创建）数据库，执行迁移与默认数据填充。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&path)
            .map_err(|e| Error::internal(format!("打开数据库 {} 失败: {e}", path.display())))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;",
        )
        .map_err(db_err)?;
        crate::schema::migrate(&conn)?;
        // 迁移 v6 新增 content_key：给历史行回填（幂等，正常启动通常 0 行）。
        crate::memory::backfill_content_keys(&conn)?;
        let store = Self {
            inner: Arc::new(Inner {
                path,
                conn: Mutex::new(conn),
            }),
        };
        store.seed_defaults()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// 在阻塞线程池中执行只读查询。
    pub async fn call<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let conn = inner.conn.lock();
            f(&conn)
        })
        .await
        .map_err(|e| Error::internal(format!("数据库任务失败: {e}")))?
    }

    /// 在阻塞线程池中执行事务（需要 `&mut Connection`）。
    pub async fn call_mut<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = inner.conn.lock();
            f(&mut conn)
        })
        .await
        .map_err(|e| Error::internal(format!("数据库任务失败: {e}")))?
    }

    fn seed_defaults(&self) -> Result<()> {
        let mut conn = self.inner.conn.lock();
        crate::schema::seed_defaults(&mut conn)
    }
}

pub(crate) fn db_err(e: rusqlite::Error) -> Error {
    Error::internal(format!("SQLite: {e}"))
}

pub(crate) fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

pub(crate) fn from_json<T: serde::de::DeserializeOwned + Default>(s: &str) -> T {
    serde_json::from_str(s).unwrap_or_default()
}

pub(crate) fn bool_to_i64(v: bool) -> i64 {
    if v {
        1
    } else {
        0
    }
}

pub(crate) fn i64_to_bool(v: i64) -> bool {
    v != 0
}
