use super::*;


use super::*;

pub(super) use crate::SUL_DB;

pub(super) use std::path::Path;


fn write_synthetic_sweep_db(
    dir: &Path,
    name: &str,
    dbnum: u32,
    db_type: &str,
    sesno: u32,
    extra_bytes: usize,
) -> PathBuf {
    const WORDS_PER_PAGE: u32 = 64;
    const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
    let put_be = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let element_word0 = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
    let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
    put_be(&mut pages[0], 0x04, 2);
    put_be(&mut pages[0], 0x08, dbnum);
    put_be(&mut pages[0], 0x20, e3d_attlib::db1_hash(db_type));
    put_be(&mut pages[0], 0x28, 1);
    put_be(&mut pages[0], 0x2C, 1);
    put_be(&mut pages[0], 0x30, 1);
    put_be(&mut pages[0], 0x34, WORDS_PER_PAGE);
    put_be(&mut pages[0], 0x38, element_word0);
    put_be(&mut pages[1], 0x00, 3);
    put_be(&mut pages[1], 0x04, u32::MAX);
    put_be(&mut pages[1], 0x0C, sesno);
    put_be(&mut pages[1], 0x1C, 2);
    put_be(&mut pages[1], 0x20, 1);
    put_be(&mut pages[2], 0x00, 5);
    let mut bytes = pages.concat();
    bytes.resize(bytes.len() + extra_bytes, 0);
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write synthetic sweep db");
    path
}


/// 启动重扫类 live 夹具眼里，一个库文件的现场事实。
///
/// 四项全部从**文件本体**取。这几条用例要模拟的正是「这个库从未解析过」，
/// 那种状态下库里没有任何登记行可读，改从水位表取就成了循环论证。
struct WatchedDbFile {
    path: PathBuf,
    db_type: String,
    /// 去扩展名的文件名，[`AiosDBManager::scan_and_check_file`] 的入参口径。
    file_stem: String,
    file_latest_sesno: i32,
}


/// 在**当前**监控目录里按 dbnum 找出正本。必须赶在把 watcher 换成一次性
/// 目录之前调用。
fn locate_watched_db(manager: &AiosDBManager, project: &str, dbnum: u32) -> WatchedDbFile {
    let path = manager
        .watch_dirs()
        .into_iter()
        .flat_map(|dir| {
            WalkDir::new(dir)
                .max_depth(INGEST_MAX_DEPTH)
                .into_iter()
                .filter_map(Result::ok)
        })
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.into_path())
        .filter(|path| is_candidate_db_file(path))
        .find(|path| try_parse_db_basic_info(path).is_some_and(|info| info.db_no == dbnum))
        .unwrap_or_else(|| panic!("监控目录里没有 dbnum={dbnum} 的库文件"));
    let db_type = try_parse_db_basic_info(&path)
        .expect("read target header")
        .db_type;
    let file_stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("target file name")
        .to_string();
    let file_latest_sesno = db_file_header::latest_sesno(&path)
        .unwrap_or_else(|error| panic!("读 dbnum={dbnum} 的最新会话号失败: {error}"))
        as i32;
    assert!(file_latest_sesno > 0, "夹具库 dbnum={dbnum} 必须含会话");
    WatchedDbFile {
        path,
        db_type,
        file_stem,
        file_latest_sesno,
    }
}


/// 环境变量里的库号；没给就用默认值，给了但不是数字要当场喊出来。
fn env_dbnum(key: &str, fallback: u32) -> u32 {
    match std::env::var(key) {
        Ok(raw) => raw
            .trim()
            .parse::<u32>()
            .unwrap_or_else(|_| panic!("{key} 必须是 u32，收到 {raw:?}")),
        Err(_) => fallback,
    }
}


/// 只含指定库副本的一次性监控目录。
///
/// 启动重扫类 live 用例一律用它，不能拿真实监控目录整面重扫：沙箱里躺着
/// 二十多个范围内却从未解析的 DESI 和一批 CATA，它们会一起进清单，而多相位
/// 屏障要靠生产 worker 的「相位切换后重扫」循环才走得完，
/// [`crate::data_interface::batch_worker::drain_queue_until_empty`] 单独消化
/// 不了（ADR-025；2026-08-17 首轮红跑实测）。
fn isolated_watch_dir(tag: &str, files: &[&WatchedDbFile]) -> PathBuf {
    let fixture = std::env::temp_dir().join(format!("aios-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&fixture);
    fs::create_dir_all(&fixture).expect("create fixture directory");
    for file in files {
        let name = file.path.file_name().expect("fixture file name");
        fs::copy(&file.path, fixture.join(name)).expect("copy fixture db file");
    }
    fixture
}


/// 队列快照里这个 dbnum 那一行；没有就是这一轮没排它。
fn queued_row(dbnum: u32) -> Option<crate::data_interface::batch_scheduler::QueueRow> {
    crate::data_interface::batch_scheduler::BatchScheduler::global()
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum)
}


/// 把登记路径从一次性目录搬回正本：对正本补一次扫描裁决，`PathMigrated` 属
/// 良性搬家、自动迁移。不还原的话，登记行会指着即将删除的临时目录，下一轮
/// 全目录扫描就把它判成文件缺失。
async fn restore_registered_path(
    mgr: &AiosDBManager,
    project: &str,
    dbnum: u32,
    file: &WatchedDbFile,
) {
    use crate::data_interface::dbnum_state::DbnumState;

    let restore = mgr
        .scan_and_check_file(
            project,
            &file.path,
            &file.file_stem,
            &file.db_type,
            dbnum,
            file.file_latest_sesno,
        )
        .await;
    assert_eq!(
        restore.gate,
        ScanGate::Proceed,
        "dbnum={dbnum} 正本回归不得阻断"
    );
    assert_eq!(
        DbnumState::read(dbnum)
            .await
            .expect("read state")
            .expect("registered state")
            .file_path,
        file.path.display().to_string(),
        "dbnum={dbnum} 登记路径必须还原到正本"
    );
}

mod part1;
mod part2;
mod extra;
