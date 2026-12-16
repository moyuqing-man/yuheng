//! 零依赖 SQLite 封装：直接调 Windows 自带的 `winsqlite3.dll`（Win10 1803+）。
//!
//! 为什么不用 rusqlite：本项目的硬约定是「不加第三方 crate，cargo build 直接出单个 exe」。
//! winsqlite3.dll 是系统组件，导出的就是标准 sqlite3 C API，这里只做最小 FFI 桥：
//! 打开库、执行 DDL、预编译语句、绑定文本、按行取文本。产出的 `.db` 是真正的
//! SQLite 文件，用任何 SQLite 工具都能打开查看。

use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/* --------------------------- 动态加载 winsqlite3 --------------------------- */

type FnOpenV2 = unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type FnExec = unsafe extern "system" fn(
    *mut c_void,
    *const c_char,
    Option<unsafe extern "system" fn(*mut c_void, c_int, *mut c_char, *mut c_void)>,
    *mut c_void,
    *mut *mut c_char,
) -> c_int;
type FnPrepare = unsafe extern "system" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *const c_char) -> c_int;
type FnStep = unsafe extern "system" fn(*mut c_void) -> c_int;
type FnColCount = unsafe extern "system" fn(*mut c_void) -> c_int;
type FnColType = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type FnColText = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_char;
type FnColBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type FnBindText =
    unsafe extern "system" fn(*mut c_void, c_int, *const c_char, c_int, Option<unsafe extern "system" fn(*mut c_void)>) -> c_int;
type FnBindNull = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type FnFinalize = unsafe extern "system" fn(*mut c_void) -> c_int;
type FnClose = unsafe extern "system" fn(*mut c_void) -> c_int;
type FnErrMsg = unsafe extern "system" fn(*mut c_void) -> *const c_char;
type FnLastId = unsafe extern "system" fn(*mut c_void) -> i64;
type FnChanges = unsafe extern "system" fn(*mut c_void) -> c_int;

struct Api {
    open_v2: FnOpenV2,
    exec: FnExec,
    prepare: FnPrepare,
    step: FnStep,
    col_count: FnColCount,
    col_type: FnColType,
    col_text: FnColText,
    col_bytes: FnColBytes,
    bind_text: FnBindText,
    bind_null: FnBindNull,
    finalize: FnFinalize,
    close: FnClose,
    errmsg: FnErrMsg,
    last_id: FnLastId,
    changes: FnChanges,
}

// DLL 句柄与函数指针在进程内全局有效，跨线程调用 sqlite 自身串行化（FULLMUTEX）。
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryA(name: *const c_char) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
}

unsafe fn sym(module: *mut c_void, name: &[u8]) -> Result<*mut c_void, String> {
    let p = GetProcAddress(module, name.as_ptr() as *const c_char);
    if p.is_null() {
        return Err(format!(
            "winsqlite3.dll 缺少符号 {}",
            String::from_utf8_lossy(&name[..name.len() - 1])
        ));
    }
    Ok(p)
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    let r = API.get_or_init(|| unsafe {
        let module = LoadLibraryA(b"winsqlite3.dll\0".as_ptr() as *const c_char);
        if module.is_null() {
            return Err("系统没有 winsqlite3.dll（需要 Windows 10 1803 以上）".to_string());
        }
        Ok(Api {
            open_v2: std::mem::transmute(sym(module, b"sqlite3_open_v2\0")?),
            exec: std::mem::transmute(sym(module, b"sqlite3_exec\0")?),
            prepare: std::mem::transmute(sym(module, b"sqlite3_prepare_v2\0")?),
            step: std::mem::transmute(sym(module, b"sqlite3_step\0")?),
            col_count: std::mem::transmute(sym(module, b"sqlite3_column_count\0")?),
            col_type: std::mem::transmute(sym(module, b"sqlite3_column_type\0")?),
            col_text: std::mem::transmute(sym(module, b"sqlite3_column_text\0")?),
            col_bytes: std::mem::transmute(sym(module, b"sqlite3_column_bytes\0")?),
            bind_text: std::mem::transmute(sym(module, b"sqlite3_bind_text\0")?),
            bind_null: std::mem::transmute(sym(module, b"sqlite3_bind_null\0")?),
            finalize: std::mem::transmute(sym(module, b"sqlite3_finalize\0")?),
            close: std::mem::transmute(sym(module, b"sqlite3_close\0")?),
            errmsg: std::mem::transmute(sym(module, b"sqlite3_errmsg\0")?),
            last_id: std::mem::transmute(sym(module, b"sqlite3_last_insert_rowid\0")?),
            changes: std::mem::transmute(sym(module, b"sqlite3_changes\0")?),
        })
    });
    r.as_ref().map_err(|e| e.clone())
}

/// 当前机器能不能用 SQLite（决定上层走数据库还是退回 JSON 文件）。
pub fn available() -> bool {
    api().is_ok()
}

/* ------------------------------- 数据库位置 ------------------------------- */

/// 测试隔离：按线程覆盖默认库路径，避免多个测试并行改进程级环境变量互相踩。
#[cfg(test)]
thread_local! {
    static TEST_DB: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_test_db(p: Option<PathBuf>) {
    TEST_DB.with(|c| *c.borrow_mut() = p);
}

/// 数据落在用户目录而不是项目根：多项目共用一个库，切项目不搬家。
pub fn default_path() -> PathBuf {
    #[cfg(test)]
    {
        if let Some(p) = TEST_DB.with(|c| c.borrow().clone()) {
            return p;
        }
    }
    if let Some(base) = crate::legacy::env_var("DB") {
        let s = base.trim();
        if !s.is_empty() {
            return PathBuf::from(s);
        }
    }
    if let Ok(base) = std::env::var("LOCALAPPDATA") {
        if !base.trim().is_empty() {
            return Path::new(&base).join("yuheng").join("yuheng.db");
        }
    }
    if let Ok(base) = std::env::var("TEMP") {
        if !base.trim().is_empty() {
            return Path::new(&base).join("yuheng").join("yuheng.db");
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".yuheng")
        .join("yuheng.db")
}

/* --------------------------------- 连接 --------------------------------- */

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const OPEN_FLAGS: c_int = 0x2 | 0x4 | 0x10000; // READWRITE | CREATE | FULLMUTEX

pub type Row = Vec<Option<String>>;
pub type Rows = Vec<Row>;

pub struct Conn {
    api: &'static Api,
    handle: *mut c_void,
}

impl Conn {
    pub fn open() -> Result<Conn, String> {
        Conn::open_at(&default_path())
    }

    pub fn open_at(path: &Path) -> Result<Conn, String> {
        let api = api()?;
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let c_path = std::ffi::CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| format!("数据库路径含非法字符: {}", path.display()))?;
        let mut handle: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { (api.open_v2)(c_path.as_ptr(), &mut handle, OPEN_FLAGS, std::ptr::null()) };
        if rc != SQLITE_OK || handle.is_null() {
            let msg = if handle.is_null() {
                format!("打开数据库失败（rc={}）", rc)
            } else {
                unsafe { CStr::from_ptr((api.errmsg)(handle)).to_string_lossy().to_string() }
            };
            if !handle.is_null() {
                unsafe { (api.close)(handle) };
            }
            return Err(format!("{}: {}", path.display(), msg));
        }
        let conn = Conn { api, handle };
        // busy_timeout 必须先设：并发下切换日志模式会短暂拿写锁。
        let _ = conn.exec("PRAGMA busy_timeout=4000;");
        // WAL 只是并发优化：拿不到锁就保持默认日志模式，
        // 不能让「切 WAL 失败」把整库判死（否则并发请求会静默返回空数组）。
        let _ = conn.exec("PRAGMA journal_mode=WAL;");
        Ok(conn)
    }

    fn error(&self) -> String {
        unsafe { CStr::from_ptr((self.api.errmsg)(self.handle)).to_string_lossy().to_string() }
    }

    pub fn exec(&self, sql: &str) -> Result<(), String> {
        let c = std::ffi::CString::new(sql).map_err(|_| "SQL 含 NUL".to_string())?;
        let rc = unsafe { (self.api.exec)(self.handle, c.as_ptr(), None, std::ptr::null_mut(), std::ptr::null_mut()) };
        if rc != SQLITE_OK {
            return Err(format!("{}（SQL: {}）", self.error(), sql));
        }
        Ok(())
    }

    pub fn query(&self, sql: &str, params: &[Option<&str>]) -> Result<Rows, String> {
        let c = std::ffi::CString::new(sql).map_err(|_| "SQL 含 NUL".to_string())?;
        let mut stmt: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { (self.api.prepare)(self.handle, c.as_ptr(), -1, &mut stmt, std::ptr::null()) };
        if rc != SQLITE_OK || stmt.is_null() {
            return Err(format!("{}（SQL: {}）", self.error(), sql));
        }
        let guard = StmtGuard { api: self.api, stmt };

        for (i, p) in params.iter().enumerate() {
            let idx = (i + 1) as c_int;
            match p {
                None => {
                    let rc = unsafe { (self.api.bind_null)(guard.stmt, idx) };
                    if rc != SQLITE_OK {
                        return Err(format!("绑定参数 {} 为 NULL 失败: {}", idx, self.error()));
                    }
                }
                Some(v) => {
                    let bytes = v.as_bytes();
                    let transient = transient_dtor();
                    let rc = unsafe {
                        (self.api.bind_text)(guard.stmt, idx, bytes.as_ptr() as *const c_char, bytes.len() as c_int, transient)
                    };
                    if rc != SQLITE_OK {
                        return Err(format!("绑定参数 {} 失败: {}", idx, self.error()));
                    }
                }
            }
        }

        let mut rows: Rows = Vec::new();
        loop {
            let rc = unsafe { (self.api.step)(guard.stmt) };
            if rc == SQLITE_ROW {
                let n = unsafe { (self.api.col_count)(guard.stmt) };
                let mut row: Row = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let ty = unsafe { (self.api.col_type)(guard.stmt, i) };
                    if ty == 5 {
                        row.push(None);
                        continue;
                    }
                    let ptr = unsafe { (self.api.col_text)(guard.stmt, i) };
                    let len = unsafe { (self.api.col_bytes)(guard.stmt, i) };
                    if ptr.is_null() || len < 0 {
                        row.push(Some(String::new()));
                        continue;
                    }
                    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
                    row.push(Some(String::from_utf8_lossy(slice).to_string()));
                }
                rows.push(row);
            } else if rc == SQLITE_DONE {
                break;
            } else {
                return Err(format!("执行查询失败（rc={}）: {}", rc, self.error()));
            }
        }
        Ok(rows)
    }

    pub fn exec_params(&self, sql: &str, params: &[Option<&str>]) -> Result<(), String> {
        // 预编译 + step 一次，保证参数安全；不能用 sqlite3_exec 拼串。
        let c = std::ffi::CString::new(sql).map_err(|_| "SQL 含 NUL".to_string())?;
        let mut stmt: *mut c_void = std::ptr::null_mut();
        let rc = unsafe { (self.api.prepare)(self.handle, c.as_ptr(), -1, &mut stmt, std::ptr::null()) };
        if rc != SQLITE_OK || stmt.is_null() {
            return Err(format!("{}（SQL: {}）", self.error(), sql));
        }
        let guard = StmtGuard { api: self.api, stmt };
        for (i, p) in params.iter().enumerate() {
            let idx = (i + 1) as c_int;
            match p {
                None => {
                    let rc = unsafe { (self.api.bind_null)(guard.stmt, idx) };
                    if rc != SQLITE_OK {
                        return Err(format!("绑定参数 {} 为 NULL 失败: {}", idx, self.error()));
                    }
                }
                Some(v) => {
                    let bytes = v.as_bytes();
                    let transient = transient_dtor();
                    let rc = unsafe {
                        (self.api.bind_text)(guard.stmt, idx, bytes.as_ptr() as *const c_char, bytes.len() as c_int, transient)
                    };
                    if rc != SQLITE_OK {
                        return Err(format!("绑定参数 {} 失败: {}", idx, self.error()));
                    }
                }
            }
        }
        let rc = unsafe { (self.api.step)(guard.stmt) };
        if rc != SQLITE_DONE && rc != SQLITE_ROW {
            return Err(format!("执行失败（rc={}）: {}", rc, self.error()));
        }
        Ok(())
    }

    pub fn last_id(&self) -> i64 {
        unsafe { (self.api.last_id)(self.handle) }
    }

    pub fn changes(&self) -> i64 {
        unsafe { (self.api.changes)(self.handle) as i64 }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        unsafe { (self.api.close)(self.handle) };
    }
}

struct StmtGuard {
    api: &'static Api,
    stmt: *mut c_void,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        unsafe { (self.api.finalize)(self.stmt) };
    }
}

fn transient_dtor() -> Option<unsafe extern "system" fn(*mut c_void)> {
    // SQLITE_TRANSIENT = (sqlite3_destructor_type)-1
    Some(unsafe { std::mem::transmute::<isize, unsafe extern "system" fn(*mut c_void)>(-1) })
}

/* --------------------------------- 测试 --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yuheng-db-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("t.db")
    }

    #[test]
    fn open_query_params_roundtrip() {
        if !available() {
            eprintln!("跳过：本机没有 winsqlite3.dll");
            return;
        }
        let path = temp_db("round");
        let c = Conn::open_at(&path).unwrap();
        c.exec("CREATE TABLE IF NOT EXISTS t(id INTEGER PRIMARY KEY, name TEXT, n INTEGER);").unwrap();
        c.exec_params("INSERT INTO t(name, n) VALUES(?, ?);", &[Some("中文"), Some("7")]).unwrap();
        c.exec_params("INSERT INTO t(name, n) VALUES(?, ?);", &[None, Some("8")]).unwrap();
        let rows = c.query("SELECT id, name, n FROM t ORDER BY id;", &[]).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1].as_deref(), Some("中文"));
        assert_eq!(rows[0][2].as_deref(), Some("7"));
        assert!(rows[1][1].is_none());
        assert!(c.last_id() >= 2);
        drop(c);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn parameter_with_quote_is_safe() {
        if !available() {
            return;
        }
        let path = temp_db("quote");
        let c = Conn::open_at(&path).unwrap();
        c.exec("CREATE TABLE t(v TEXT);").unwrap();
        c.exec_params("INSERT INTO t(v) VALUES(?);", &[Some("a'b\"c;drop table t")]).unwrap();
        let rows = c.query("SELECT v FROM t;", &[]).unwrap();
        assert_eq!(rows[0][0].as_deref(), Some("a'b\"c;drop table t"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
