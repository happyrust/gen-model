use super::*;
use crate::history::cancel::CancelOnDrop;
use tokio::sync::Notify;

static WAKE: Notify = Notify::const_new();

pub(crate) fn wake() {
    WAKE.notify_one();
}

/// 一次只处理一个窗口。通过完成标记恢复，慢库和损坏的历史页不阻塞其他库及入库水位。
pub async fn run(index: ChangeIndex, paused: impl Fn() -> bool + Send + Sync) {
    let mut installed = false;
    let mut seen = BTreeMap::<u32, (String, u32, usize)>::new();
    let mut retry = BTreeMap::<u32, Instant>::new();
    loop {
        if paused() {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            continue;
        }
        if !installed && let Err(error) = index.install().await {
            log::warn!("变更索引初始化失败，将重试: {error:#}");
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            continue;
        }
        installed = true;
        let mut busy = false;
        match crate::store_ops::dbnum_state::list_registered_on(&index.db).await {
            Ok(dbs) => {
                for db in dbs {
                    if paused() {
                        break;
                    }
                    if db.applied_sesno <= 0
                        || !(db.db_type.eq_ignore_ascii_case("DESI")
                            || db.db_type.eq_ignore_ascii_case("ISOD"))
                    {
                        continue;
                    }
                    let dbnum = db.dbnum;
                    let applied = db.applied_sesno as u32;
                    if seen.get(&dbnum).is_some_and(|(_, _, pos)| *pos == 0)
                        && retry
                            .get(&dbnum)
                            .is_some_and(|t| t.elapsed().as_secs() >= 60)
                    {
                        seen.remove(&dbnum);
                        retry.remove(&dbnum);
                    }
                    let previous = seen.get(&dbnum).cloned();
                    let dest = index.clone();
                    let cancel = CancelToken::new();
                    let _stop = CancelOnDrop(cancel.clone());
                    let step = tokio::task::spawn_blocking(move || {
                        dest.step(dbnum, applied, previous, cancel)
                    })
                    .await;
                    match step {
                        Ok(Ok((fingerprint, cursor, incomplete))) => {
                            if incomplete {
                                retry.entry(dbnum).or_insert_with(Instant::now);
                            }
                            busy |= cursor > 0;
                            seen.insert(dbnum, (fingerprint, applied, cursor));
                        }
                        Ok(Err(e)) => log::warn!("DB {dbnum} 变更索引补齐失败: {e:#}"),
                        Err(e) => log::warn!("DB {dbnum} 变更索引任务退出: {e}"),
                    }
                }
            }
            Err(e) => log::warn!("读取索引水位失败: {e:#}"),
        }
        tokio::select! {
            _ = WAKE.notified() => (),
            _ = tokio::time::sleep(std::time::Duration::from_millis(if busy { 300 } else { 15000 })) => (),
        }
    }
}

impl ChangeIndex {
    fn step(
        &self,
        dbnum: u32,
        applied: u32,
        previous: Option<(String, u32, usize)>,
        cancel: CancelToken,
    ) -> anyhow::Result<(String, usize, bool)> {
        let service = source_service()?;
        self.step_on_source(&service, dbnum, applied, previous, cancel)
    }

    pub(super) fn step_on_source(
        &self,
        service: &E3dModelService,
        dbnum: u32,
        applied: u32,
        previous: Option<(String, u32, usize)>,
        cancel: CancelToken,
    ) -> anyhow::Result<(String, usize, bool)> {
        let file = service.source_file(dbnum)?;
        let fingerprint = source_fingerprint(file)?;
        let previous = previous.filter(|(fp, top, _)| fp == &fingerprint && *top == applied);
        if let Some((_, _, 0)) = previous {
            return Ok((fingerprint, 0, false));
        }
        let chain = self.saved_chain(file, &fingerprint)?;
        let top = chain
            .iter()
            .position(|s| s.sesno == applied)
            .context("水位不在保存链上")?;
        let mut pos = previous.map_or(top, |(_, _, n)| n.min(top));
        let runtime = Handle::try_current()?;
        let mut incomplete = false;
        for _ in 0..8 {
            if pos == 0 {
                break;
            }
            let a = chain[pos - 1].sesno;
            let stamp = &chain[pos];
            let win = self.window(file, dbnum, a, stamp.sesno)?;
            pos -= 1;
            if runtime
                .block_on(self.manifest(&win))?
                .is_some_and(|m| m.count <= SMALL_WINDOW || m.directory.is_some())
            {
                continue;
            }
            let (manifest, rows) = match materialize(service, file, dbnum, a, stamp, &cancel) {
                Ok(result) => result,
                Err(e) => {
                    log::warn!(
                        "DB {dbnum} 窗口 {a}..{} 暂时无法生成，先补较早的保存: {e:#}",
                        stamp.sesno
                    );
                    incomplete = true;
                    break;
                }
            };
            runtime.block_on(self.publish(&win, manifest, &rows, file, &fingerprint, &cancel))?;
            break;
        }
        Ok((fingerprint, pos, incomplete))
    }
}
