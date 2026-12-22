use aios_e3d_record::db_file_header::{DbFileHeader, session_chain};
use std::path::{Component, Path};

use super::case::Case;

// Use a real predecessor. Catalogue session numbers can have gaps after compaction.
fn predecessor(chain: &[u32]) -> Result<(u32, u32), &'static str> {
    match chain {
        [.., previous, latest] if *previous > 0 && previous < latest => Ok((*previous, *latest)),
        _ => Err("目录回放至少需要两次递增的真实保存"),
    }
}

pub(super) fn resolve(case: &mut Case, project: &Path) -> Result<(), String> {
    let Some(seed) = &case.catalogue_seed else {
        return Ok(());
    };
    let path = Path::new(&seed.file);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("目录库必须是影子工程内的相对路径".into());
    }
    let path = project.join(path);
    let file = path
        .canonicalize()
        .map_err(|e| format!("读取目录库 {} 失败: {e}", path.display()))?;
    if !file.starts_with(project.canonicalize().map_err(|e| e.to_string())?) {
        return Err("目录库指向影子工程之外".into());
    }
    let head = DbFileHeader::read(&file).map_err(|e| e.to_string())?;
    if head.db_type != "CATA" || head.dbnum <= 0 || head.dbnum as u32 != seed.dbnum {
        return Err(format!(
            "目录库身份不符，预期 CATA {}，实际 {} {}",
            seed.dbnum, head.db_type, head.dbnum
        ));
    }
    let chain = session_chain(&file).map_err(|e| e.to_string())?;
    let sesnos: Vec<_> = chain.iter().map(|s| s.sesno).collect();
    let (base, end) = predecessor(&sesnos)?;
    if end != head.latest_sesno() {
        return Err("读取目录会话链期间文件发生变化".into());
    }
    let init = case.init.as_mut().ok_or("目录回放缺少 init 断言")?;
    if !init.expect_catalogue_stamp_only.contains(&seed.design)
        && !init
            .expect_catalogue_out_of_scope_behind
            .contains(&seed.design)
    {
        return Err("目录预置目标与设计库断言不一致".into());
    }
    if init.expect_catalogue_stamp_only.contains(&seed.design) {
        init.expect_catalogue_stamp_gt
            .insert(seed.dbnum, u64::from(base));
    }
    case.seed.push(format!(
        "UPSERT dbnum_watermark:{0} SET dbnum = {0}, model_catalogue_sessions = [{{ dbnum: {1}, session: {base} }}];",
        seed.design, seed.dbnum,
    ));
    eprintln!(
        "[catalogue-seed] 设计库 {}，目录 {}，会话 {base} → {end}",
        seed.design, seed.dbnum
    );
    Ok(())
}

#[test]
fn catalogue_seed_follows_the_recorded_chain() {
    assert_eq!(predecessor(&[1, 237, 238, 262, 263]), Ok((262, 263)));
    assert_eq!(predecessor(&[1, 237, 262]), Ok((237, 262)));
    for invalid in [&[][..], &[1], &[1, 1], &[20, 13], &[0, 5]] {
        assert!(predecessor(invalid).is_err());
    }
}
