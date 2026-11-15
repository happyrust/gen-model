//! 来源包与已装包的方向判定（升级设计 4.4、7.2）：组件 semver 为主，同版本再看 sha256。
//!
//! 面板（`deploy-dash`）在预览时用一次，代理（`deploy-agent`）在收清单时用一次，两边必须同一套结论，
//! 所以判定放在 proto 里、只有这一份实现。
//!
//! 规矩：
//! - 按 `component.id` 配对，逐对比 semver（取字符串里第一个 `\d+\.\d+\.\d+`）。
//! - 任一来源比已装新 → [`ReleaseOrder::Newer`]；任一比已装旧 → [`ReleaseOrder::Older`]。
//!   两边同时出现（有升有降）时按 `Newer` 放行——升级本来就会带几处回退，不能因此挡住整包。
//! - 全部相等时看「有没有新增组件」和「配对组件 sha256 有没有差异」：有差异就是 `Newer`
//!   （同版本号但内容不同，照推）。
//! - 一个 semver 都解析不出来时，退回只看 sha256 差异。
//! - `created_at` 不参与判定，只用在文案里：合成清单的 `created_at = now`，让它永不因「更旧」被挡。

use crate::{UpgradeComponent, UpgradeReleaseId};

/// 来源包相对已装包的方向。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReleaseOrder {
    /// 来源包比已装的旧。
    Older,
    /// 一模一样（组件、版本、sha256 都没有差异）。
    #[default]
    Same,
    /// 来源包比已装的新，或者同版本但内容不同。
    Newer,
}

/// 取字符串里第一个 `\d+\.\d+\.\d+`（`0.1.44`、`v0.1.45-rc1`、`build 1.2.3.4` 都认前三个数）。
pub fn semver_of(v: &str) -> Option<(u64, u64, u64)> {
    let mut from = 0usize;
    while from < v.len() {
        if let Some(t) = triple_at(&v[from..]) {
            return Some(t);
        }
        from += 1;
    }
    None
}

/// 从 `s` 开头解析 `\d+\.\d+\.\d+`；不是三段点分数字就是 `None`。
fn triple_at(s: &str) -> Option<(u64, u64, u64)> {
    let mut nums = [0u64; 3];
    let mut it = s.char_indices().peekable();
    for slot in 0..3 {
        let start = it.peek()?.0;
        let mut end = start;
        while let Some(&(i, c)) = it.peek() {
            if c.is_ascii_digit() {
                end = i + 1;
                it.next();
            } else {
                break;
            }
        }
        if end == start {
            return None;
        }
        nums[slot] = s.get(start..end)?.parse().ok()?;
        if slot < 2 {
            match it.peek() {
                Some(&(_, '.')) => {
                    it.next();
                }
                _ => return None,
            }
        }
    }
    Some((nums[0], nums[1], nums[2]))
}

/// 来源包相对已装包的方向。`src` / `cur` 两个 release 只用于调用处的可读性，判定不看它们。
pub fn compare_release(
    src: &UpgradeReleaseId,
    src_comps: &[UpgradeComponent],
    cur: &UpgradeReleaseId,
    cur_comps: &[UpgradeComponent],
) -> ReleaseOrder {
    let _ = (src, cur);
    let mut newer = false;
    let mut older = false;
    let mut added = false;
    let mut sha_diff = false;
    let mut any_semver = false;

    for c in src_comps {
        let Some(o) = cur_comps.iter().find(|o| o.id == c.id) else {
            // 已装清单里没有这个部件：新增
            added = true;
            continue;
        };
        if !c.sha256.is_empty() && !o.sha256.is_empty() && c.sha256 != o.sha256 {
            sha_diff = true;
        }
        if let (Some(a), Some(b)) = (semver_of(&c.version), semver_of(&o.version)) {
            any_semver = true;
            if a > b {
                newer = true;
            } else if a < b {
                older = true;
            }
        }
    }

    if newer {
        return ReleaseOrder::Newer;
    }
    if older {
        return ReleaseOrder::Older;
    }
    if !any_semver {
        // 版本号都认不出来：只看内容有没有变
        return if sha_diff || added { ReleaseOrder::Newer } else { ReleaseOrder::Same };
    }
    if added || sha_diff {
        ReleaseOrder::Newer
    } else {
        ReleaseOrder::Same
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(id: &str, version: &str, sha: &str) -> UpgradeComponent {
        UpgradeComponent { id: id.into(), version: version.into(), sha256: sha.into(), ..Default::default() }
    }

    fn rel(version: &str, created_at: &str) -> UpgradeReleaseId {
        UpgradeReleaseId { name: "pkg".into(), version: version.into(), channel: "rc".into(), created_at: created_at.into() }
    }

    fn cmp(src: &[UpgradeComponent], cur: &[UpgradeComponent]) -> ReleaseOrder {
        compare_release(&rel("v9", "2026-01-01T00:00:00+08:00"), src, &rel("v1", "2026-01-02T00:00:00+08:00"), cur)
    }

    #[test]
    fn semver_takes_the_first_triple() {
        assert_eq!(semver_of("0.1.44"), Some((0, 1, 44)));
        assert_eq!(semver_of("v0.1.45-rc1"), Some((0, 1, 45)));
        assert_eq!(semver_of("build 1.2.3.4"), Some((1, 2, 3)));
        assert_eq!(semver_of("1.2"), None);
        assert_eq!(semver_of(""), None);
        assert_eq!(semver_of("abc"), None);
        assert_eq!(semver_of("1.2.3"), Some((1, 2, 3)));
    }

    #[test]
    fn component_bump_is_newer_and_downgrade_is_older() {
        assert_eq!(cmp(&[comp("backend", "0.1.45", "aa")], &[comp("backend", "0.1.44", "bb")]), ReleaseOrder::Newer);
        assert_eq!(cmp(&[comp("backend", "0.1.43", "aa")], &[comp("backend", "0.1.44", "bb")]), ReleaseOrder::Older);
    }

    #[test]
    fn mixed_bump_and_downgrade_goes_newer() {
        let src = [comp("backend", "0.1.45", "aa"), comp("frontend", "1.0.0", "ff")];
        let cur = [comp("backend", "0.1.44", "bb"), comp("frontend", "1.0.1", "ee")];
        assert_eq!(cmp(&src, &cur), ReleaseOrder::Newer);
    }

    #[test]
    fn identical_components_and_hashes_are_same() {
        let same = [comp("backend", "0.1.44", "aa")];
        assert_eq!(cmp(&same, &same), ReleaseOrder::Same);
    }

    #[test]
    fn same_version_with_other_hash_is_newer() {
        assert_eq!(cmp(&[comp("backend", "0.1.44", "aa")], &[comp("backend", "0.1.44", "bb")]), ReleaseOrder::Newer);
    }

    #[test]
    fn a_new_component_is_newer() {
        let src = [comp("backend", "0.1.44", "aa"), comp("rs-server", "0.3.0", "cc")];
        let cur = [comp("backend", "0.1.44", "aa")];
        assert_eq!(cmp(&src, &cur), ReleaseOrder::Newer);
    }

    #[test]
    fn without_semver_it_falls_back_to_hashes() {
        let src = [comp("backend-files", "", "aa")];
        let cur = [comp("backend-files", "", "aa")];
        assert_eq!(cmp(&src, &cur), ReleaseOrder::Same);
        let src2 = [comp("backend-files", "", "aa")];
        let cur2 = [comp("backend-files", "", "bb")];
        assert_eq!(cmp(&src2, &cur2), ReleaseOrder::Newer);
    }

    #[test]
    fn created_at_does_not_block() {
        // 来源 created_at 更旧，但版本更新：照样 Newer（合成清单 created_at = now 的依赖就在这里）
        let src = rel("v2", "2020-01-01T00:00:00+08:00");
        let cur = rel("v1", "2026-11-13T00:00:00+08:00");
        assert_eq!(compare_release(&src, &[comp("backend", "0.2.0", "aa")], &cur, &[comp("backend", "0.1.0", "bb")]), ReleaseOrder::Newer);
    }
}
