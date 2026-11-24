//! 基准的版本标记与比对前的版本校验（GitHub #126）。
//!
//! 基准 RVM 必须与项目数据是同一个 E3D 版本：拿 2.1 的基准去比 3.1 的项目数据（或反过来）会出少量构件级
//! 的假差异——`only_baseline` / `only_generated` / `off` / `kind_differ` 各来一点，形态与真的模型差异分不开。
//! 2026-11-08 那两批（`output/rvm-check-fused/all`、`oldpath-79`）就是这么踩的：`_deploy` 里的基准是
//! E3D 2.1 导出（见其 `PROVENANCE.txt`），拿去比本地的 3.1 库。
//!
//! 这里只做两件事：**读**基准目录的版本标记（本模块写的 `baseline-provenance.json`，或人写的
//! `PROVENANCE.txt`），以及把它与当前项目数据的 E3D 版本对一下。不拒绝运行——同一份数据有两种合法写法，
//! 版本标记也可能缺失；结论随运行记录走，查询与界面按它区分。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 本模块写的版本标记：基准目录（`--baseline-dir`）或产物目录根下。
pub const MARKER_FILE: &str = "baseline-provenance.json";
/// 人写的说明文件（`_deploy/ams-server/backend/baselines/PROVENANCE.txt` 就是这一份）。
pub const PROVENANCE_TXT: &str = "PROVENANCE.txt";

/// 基准的版本标记：E3D 版本与数据来源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineProvenance {
    /// 归一后的写法：`e3d210` / `e3d31`。
    pub e3d_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdb: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    /// 导出批次（`output/rvm-check-batch/20261108-e3d21-full` 一类）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    /// 从哪个文件读到的（`baseline-provenance.json` / `PROVENANCE.txt`）。读的是 JSON 时没有这一格。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_from: Option<String>,
}

/// 比对前的版本结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VersionVerdict {
    /// 基准与项目数据同一个 E3D 版本。
    Match,
    /// 两边版本不同（或版本标记缺、项目侧版本不明）：这一批比出来的差异里会混进版本错配的假差异。
    Mismatch {
        baseline: String,
        project: String,
    },
    /// 基准没有版本标记（旧基准）：照跑，但无法校验。
    Unmarked,
    /// 基准有标记，但项目数据的版本未知（配置读不出、或写了认不出的值）：不比，既不说一致也不说不一致。
    ProjectUnknown,
}

/// 一次版本校验的全部事实：基准侧读到了什么、项目侧是什么版本、找过哪些位置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineVersionCheck {
    /// 基准侧的版本标记；读不到就是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BaselineProvenance>,
    /// 当前项目数据用的 E3D 版本（`DbOption.e3d_version`，没配就是默认的 `e3d210`）；未知时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_version: Option<String>,
    /// 项目侧版本未知的原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_unknown: Option<String>,
    /// 找过的位置（给人看的那句话里点名）。
    pub looked_for: Vec<String>,
    /// 标记文件在、但读不成的那几句（JSON 解析失败、版本认不出）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marker_problems: Vec<String>,
}

/// 版本不一致那一笔：进 `run.json`、`summary.json` 与库里的运行行（`RunRow::baseline_version`），
/// 查询与界面据此区分「这一次的差异里混进了版本错配」。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineVersionMismatch {
    /// 基准的 E3D 版本（归一后）。
    pub baseline_version: String,
    /// 项目数据的 E3D 版本（归一后）。
    pub project_version: String,
    /// 基准标记从哪个文件读到的。
    pub marker: String,
    /// 基准的数据来源（标记里写了的话）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// 基准的导出批次（标记里写了的话）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
}

impl BaselineVersionMismatch {
    /// 给人看的那一句：两边各是什么版本、后果是什么、怎么办。
    pub fn warning(&self) -> String {
        format!(
            "警告：基准的 E3D 版本 {} 与项目数据的 {} 不一致（基准标记：{}{}{}）。\
             两版数据之间的差异会以 only_baseline / only_generated / off / kind_differ 的形式混进结果，\
             与真的模型差异分不开——换一份同版本的基准再比（导出基准与比对用同一套项目数据）。",
            self.baseline_version,
            self.project_version,
            self.marker,
            self.project
                .as_deref()
                .map(|project| format!("，数据来源 {project}"))
                .unwrap_or_default(),
            self.batch
                .as_deref()
                .map(|batch| format!("，导出批次 {batch}"))
                .unwrap_or_default(),
        )
    }
}

impl BaselineVersionCheck {
    pub fn verdict(&self) -> VersionVerdict {
        match (&self.baseline, &self.project_version) {
            (None, _) => VersionVerdict::Unmarked,
            (Some(_), None) => VersionVerdict::ProjectUnknown,
            (Some(provenance), Some(project)) if provenance.e3d_version == *project => {
                VersionVerdict::Match
            }
            (Some(provenance), Some(project)) => VersionVerdict::Mismatch {
                baseline: provenance.e3d_version.clone(),
                project: project.clone(),
            },
        }
    }

    /// 这次校验要对人说的话，整批说一次：标记读不成的、版本不一致的警告、没有标记或项目版本未知的提示。
    /// 一致且标记完好时为空。
    pub fn notes(&self) -> Vec<String> {
        let mut notes = self.marker_problems.clone();
        if let Some(mismatch) = self.mismatch() {
            notes.push(mismatch.warning());
        }
        notes.extend(self.unmarked_note());
        notes.extend(self.project_unknown_note());
        notes
    }

    /// 基准有标记、项目侧版本未知那一句。
    pub fn project_unknown_note(&self) -> Option<String> {
        (self.verdict() == VersionVerdict::ProjectUnknown).then(|| {
            format!(
                "提示：项目数据的 E3D 版本未知（{}），基准是 {} 的导出，这次核对无法校验两边是否一致。",
                self.project_unknown.as_deref().unwrap_or("原因不明"),
                self.baseline
                    .as_ref()
                    .map_or("", |provenance| provenance.e3d_version.as_str()),
            )
        })
    }

    /// 版本不一致时的那一笔；一致或没有标记时为 `None`（一致时运行记录与改动前逐字段相同）。
    pub fn mismatch(&self) -> Option<BaselineVersionMismatch> {
        let VersionVerdict::Mismatch {
            baseline,
            project,
        } = self.verdict()
        else {
            return None;
        };
        let provenance = self.baseline.as_ref()?;
        Some(BaselineVersionMismatch {
            baseline_version: baseline,
            project_version: project,
            marker: provenance
                .read_from
                .clone()
                .unwrap_or_else(|| MARKER_FILE.to_string()),
            project: provenance.project.clone(),
            batch: provenance.batch.clone(),
        })
    }

    /// 没有版本标记的旧基准那一句：照跑，但这一批的结论没有版本校验。
    pub fn unmarked_note(&self) -> Option<String> {
        (self.verdict() == VersionVerdict::Unmarked).then(|| {
            let project = self.project_version.as_deref().unwrap_or("未知");
            format!(
                "提示：基准没有 E3D 版本标记（找过：{}），这次核对无法校验基准与项目数据的版本是否一致。\
                 项目数据是 {project}；基准若是另一个版本的导出，差异里会混进版本错配的假差异。\
                 在基准目录写一份 {MARKER_FILE}（{{\"e3d_version\": \"{}\"}}）即可开始校验。",
                if self.looked_for.is_empty() {
                    "（未给基准目录）".to_string()
                } else {
                    self.looked_for.join("、")
                },
                self.project_version.as_deref().unwrap_or("<基准的版本>"),
            )
        })
    }
}

/// 版本写法归一：`e3d210` / `E3D 2.1` / `2.10` → `e3d210`；`e3d31` / `3.1` → `e3d31`。
///
/// 认不出给 `None`（不拿它去比，免得把 `unknown` 当成一个版本）。
///
/// 白名单只留真实存在的两代（`210|21|31|310|3`）。GitHub #169：此前 `other` 分支会
/// 把任何数字串包成 `e3d<数字>`，于是 `E3D 版本: 2`（少写一位）、`e3d2024`（写成了
/// 年份）、`e3d999` 全都变成一个「版本」，与项目数据一比必然不一致——而这条警告
/// 说「差异里混进了版本错配」，会把人引到错误的方向。认不出就是认不出，交给
/// `PROVENANCE.txt` 的下一行或「无法校验」那句话。
pub fn normalize_e3d_version(raw: &str) -> Option<String> {
    let text = raw.trim().to_ascii_lowercase();
    // 先剥 `e3d` 前缀：`e3d210` 里的 `3` 属于前缀，不能跟 `210` 连成 `3210`。
    // 剥完再取第一个词——`E3D 2.1` 剥成 `2.1`、`e3d210（…2.10…）` 剥成 `210（…`，
    // 后者按括号切开只留 `210`。
    let body = text.strip_prefix("e3d").unwrap_or(&text).trim();
    let first_word = body
        .split(|ch: char| ch.is_whitespace() || ch == '（' || ch == '(' || ch == '，' || ch == ',')
        .find(|word| !word.is_empty())
        .unwrap_or("");
    let digits: String = first_word
        .chars()
        .filter(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    if digits.is_empty() {
        return None;
    }
    let trimmed = digits.trim_matches('.').to_string();
    let compact: String = trimmed.chars().filter(|ch| *ch != '.').collect();
    match compact.as_str() {
        "210" | "21" => Some("e3d210".to_string()),
        "31" | "310" | "3" => Some("e3d31".to_string()),
        _ => None,
    }
}

/// 当前项目数据用的 E3D 版本（归一后）。配置了 `e3d_version` 就用它，没配就是 schema 加载的默认那一版。
///
/// 配置读不出来、或写了认不出的值时给 `Err`（原因），**不**退回默认：那时「项目数据是 2.1」只是猜的，
/// 猜错就会把一份同版本的基准判成版本错配，或反过来。调用方把它当「未知」，不拿去比（GitHub #169）。
pub fn project_e3d_version() -> Result<String, String> {
    project_version_from(crate::options::configured_e3d_version())
}

fn project_version_from(configured: Result<Option<String>, String>) -> Result<String, String> {
    match configured {
        Ok(Some(raw)) => normalize_e3d_version(&raw).ok_or_else(|| {
            format!("DbOption 里的 e3d_version = {raw:?} 认不出来（写 e3d210 / e3d31 之一）")
        }),
        Ok(None) => Ok(
            normalize_e3d_version(crate::data_interface::direct_store::DEFAULT_E3D_VERSION)
                .unwrap_or_else(|| "e3d210".to_string()),
        ),
        Err(error) => Err(format!("读 DbOption 的 e3d_version 失败：{error}")),
    }
}

/// 从 `PROVENANCE.txt` 那种人写的说明里读 E3D 版本：认 `E3D 版本: e3d210` / `E3D 版本：e3d210` 这一行。
fn version_from_provenance_text(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        // 不是版本行的（标题、空行、别的字段）跳过——以前这里用 `?`，第一行不匹配就整个函数返回
        // `None`，后面真正的版本行再也看不到。
        let Some(rest) = line
            .strip_prefix("E3D 版本")
            .or_else(|| line.strip_prefix("E3D版本"))
            .or_else(|| line.strip_prefix("e3d 版本"))
        else {
            continue;
        };
        let rest = rest.trim_start_matches([':', '：']).trim();
        if let Some(version) = normalize_e3d_version(rest) {
            return Some(version);
        }
    }
    None
}

/// 在 `dir` 里找版本标记：先看本模块写的 JSON，再看人写的 `PROVENANCE.txt`。
pub fn read_marker(dir: &Path) -> Option<BaselineProvenance> {
    read_marker_noting(dir).0
}

/// [`read_marker`]，外加标记文件在、但读不成的那几句话。
///
/// JSON 解析失败或版本认不出来时继续看 `PROVENANCE.txt`（一份手写坏的 JSON 不许把写对了的
/// `PROVENANCE.txt` 一起挡掉），但要说出来：静默跳过的话，人只看到「读的是 PROVENANCE.txt」，
/// 不知道 JSON 坏了（GitHub #169）。
fn read_marker_noting(dir: &Path) -> (Option<BaselineProvenance>, Vec<String>) {
    let mut problems = Vec::new();
    let json = dir.join(MARKER_FILE);
    match std::fs::read(&json) {
        Ok(bytes) => match serde_json::from_slice::<BaselineProvenance>(&bytes) {
            Ok(mut provenance) => match normalize_e3d_version(&provenance.e3d_version) {
                Some(version) => {
                    provenance.e3d_version = version;
                    return (Some(provenance), problems);
                }
                None => problems.push(format!(
                    "提示：{} 里的 e3d_version = {:?} 认不出来，改看 {PROVENANCE_TXT}",
                    json.display(),
                    provenance.e3d_version
                )),
            },
            Err(error) => problems.push(format!(
                "提示：{} 解析失败（{error}），改看 {PROVENANCE_TXT}",
                json.display()
            )),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => problems.push(format!(
            "提示：{} 读不出来（{error}），改看 {PROVENANCE_TXT}",
            json.display()
        )),
    }
    let Ok(text) = std::fs::read_to_string(dir.join(PROVENANCE_TXT)) else {
        return (None, problems);
    };
    let Some(version) = version_from_provenance_text(&text) else {
        return (None, problems);
    };
    let line_with = |needle: &str| {
        text.lines()
            .map(str::trim)
            .find(|line| line.starts_with(needle))
            .map(|line| {
                line.trim_start_matches(needle)
                    .trim_start_matches([':', '：'])
                    .trim()
                    .to_string()
            })
            .filter(|value| !value.is_empty())
    };
    (
        Some(BaselineProvenance {
            e3d_version: version,
            project: line_with("项目数据"),
            mdb: None,
            exported_at: line_with("生成时间"),
            batch: line_with("导出批次"),
            read_from: Some(PROVENANCE_TXT.to_string()),
        }),
        problems,
    )
}

/// 写版本标记（导出基准之后调；同一个目录重写覆盖）。返回写到的路径。
pub fn write_marker(dir: &Path, provenance: &BaselineProvenance) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(MARKER_FILE);
    let body = serde_json::to_vec_pretty(provenance).unwrap_or_default();
    std::fs::write(&path, body)?;
    Ok(path)
}

/// 校验基准版本：`baseline_dir` 给了就看它，否则看产物目录根（`--stage compare` 复用旧产物时，
/// 上一轮导出留下的标记就在那里）。`project_version` 是 [`project_e3d_version`] 的结果，`Err` 即「未知」。
pub fn check(
    out_root: &Path,
    baseline_dir: Option<&Path>,
    project_version: &Result<String, String>,
) -> BaselineVersionCheck {
    let dir = baseline_dir.unwrap_or(out_root);
    let (baseline, marker_problems) = read_marker_noting(dir);
    BaselineVersionCheck {
        baseline,
        project_version: project_version.as_ref().ok().cloned(),
        project_unknown: project_version.as_ref().err().cloned(),
        looked_for: vec![
            dir.join(MARKER_FILE).display().to_string(),
            dir.join(PROVENANCE_TXT).display().to_string(),
        ],
        marker_problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rvm-check-baseline-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// GitHub #126：基准目录里的 `PROVENANCE.txt`（`_deploy` 里那一份就是它）与项目数据版本不一致时，
    /// 校验给得出结论与那一句告警；一致时没有那一笔；没有标记的旧基准照跑、给一句「无法校验」。
    #[test]
    fn the_baseline_version_marker_is_read_and_compared_with_the_project_version() {
        assert_eq!(normalize_e3d_version("e3d210").as_deref(), Some("e3d210"));
        assert_eq!(normalize_e3d_version("E3D 2.1").as_deref(), Some("e3d210"));
        assert_eq!(normalize_e3d_version("3.1").as_deref(), Some("e3d31"));
        assert_eq!(normalize_e3d_version("e3d31").as_deref(), Some("e3d31"));
        assert_eq!(normalize_e3d_version("unknown"), None);

        let dir = temp_dir("provenance");
        std::fs::write(
            dir.join(PROVENANCE_TXT),
            "RVM 基准文件来源与版本说明\n\
             \n\
             生成时间: 2026-11-08\n\
             导出批次: output/rvm-check-batch/20261108-e3d21-full\n\
             E3D 版本: e3d210（AVEVA Everything3D 2.1 / 2.10，schema pack e3d210）\n\
             项目数据: AMS 项目 E3D 2.1 数据（AvevaMarineSample / AvevaCatalogue）\n",
        )
        .unwrap();
        let read = read_marker(&dir).expect("PROVENANCE.txt 里有版本");
        assert_eq!(read.e3d_version, "e3d210");
        assert_eq!(read.read_from.as_deref(), Some(PROVENANCE_TXT));
        assert_eq!(
            read.batch.as_deref(),
            Some("output/rvm-check-batch/20261108-e3d21-full")
        );
        assert!(read.project.unwrap().starts_with("AMS 项目 E3D 2.1 数据"));

        // 3.1 的项目数据配 2.1 的基准：结论是不一致，那一笔带两边的版本与标记来源。
        let mismatched = check(&dir, Some(&dir), &Ok("e3d31".to_string()));
        assert_eq!(
            mismatched.verdict(),
            VersionVerdict::Mismatch {
                baseline: "e3d210".to_string(),
                project: "e3d31".to_string(),
            }
        );
        let stamp = mismatched.mismatch().expect("不一致要留痕");
        assert_eq!(stamp.baseline_version, "e3d210");
        assert_eq!(stamp.project_version, "e3d31");
        assert_eq!(stamp.marker, PROVENANCE_TXT);
        let warning = stamp.warning();
        assert!(
            warning.starts_with("警告：")
                && warning.contains("e3d210")
                && warning.contains("e3d31")
                && warning.contains(PROVENANCE_TXT)
                && warning.contains("换一份同版本的基准"),
            "{warning}"
        );
        assert_eq!(mismatched.unmarked_note(), None);

        // 同一个版本：没有那一笔，也没有「无法校验」的提示。
        let matched = check(&dir, Some(&dir), &Ok("e3d210".to_string()));
        assert_eq!(matched.verdict(), VersionVerdict::Match);
        assert_eq!(matched.mismatch(), None);
        assert_eq!(matched.unmarked_note(), None);

        // 没有标记的旧基准：照跑，提示无法校验（点名找过的位置）。
        let empty = temp_dir("unmarked");
        let unmarked = check(&empty, Some(&empty), &Ok("e3d210".to_string()));
        assert_eq!(unmarked.verdict(), VersionVerdict::Unmarked);
        assert_eq!(unmarked.mismatch(), None);
        let note = unmarked.unmarked_note().expect("没有标记要提示");
        assert!(
            note.starts_with("提示：") && note.contains(MARKER_FILE) && note.contains("e3d210"),
            "{note}"
        );

        // 导出基准时写下的标记（本模块写的 JSON）优先于 PROVENANCE.txt，写出去也读得回。
        let written = BaselineProvenance {
            e3d_version: "e3d31".to_string(),
            project: Some("AvevaMarineSample".to_string()),
            mdb: Some("/ALL".to_string()),
            exported_at: Some("2026-11-13T16:00:00+08:00".to_string()),
            batch: None,
            read_from: None,
        };
        write_marker(&dir, &written).unwrap();
        let back = read_marker(&dir).expect("JSON 标记");
        assert_eq!(back.e3d_version, "e3d31");
        assert_eq!(back.read_from, None);
        let now = check(&dir, Some(&dir), &Ok("e3d210".to_string()));
        assert_eq!(now.mismatch().expect("反过来也不一致").marker, MARKER_FILE);

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    /// GitHub #169：认不出的写法不许被包成 `e3d<数字>`。`2`（少写一位）、`2024`（写成
    /// 年份）、`999` 都不是版本，包成版本之后与项目数据一比必然不一致——那条警告会说
    /// 「差异里混进了版本错配」，把人引到错误的方向。
    #[test]
    fn only_the_two_real_generations_normalize_to_a_version() {
        for raw in ["2", "e3d2", "2024", "e3d2024", "999", "e3d999", "0", "1", ""] {
            assert_eq!(normalize_e3d_version(raw), None, "{raw:?} 不该被认成版本");
        }
        // 白名单原样保留：两代的几种写法都认。
        for (raw, want) in [
            ("210", "e3d210"),
            ("21", "e3d210"),
            ("2.1", "e3d210"),
            ("2.10", "e3d210"),
            ("e3d210", "e3d210"),
            ("E3D 2.1", "e3d210"),
            ("3", "e3d31"),
            ("31", "e3d31"),
            ("310", "e3d31"),
            ("3.1", "e3d31"),
            ("e3d31", "e3d31"),
        ] {
            assert_eq!(normalize_e3d_version(raw).as_deref(), Some(want), "{raw:?}");
        }
    }

    /// GitHub #169：`baseline-provenance.json` 在、但里面的版本写法认不出来时，继续看
    /// `PROVENANCE.txt`。以前那一句是 `?`，一份手写坏的 JSON 会把同目录里写对了的
    /// `PROVENANCE.txt` 一起挡掉，结论从「版本不一致」退化成「没有标记、无法校验」。
    #[test]
    fn an_unreadable_json_marker_falls_back_to_the_provenance_text() {
        let dir = temp_dir("bad-json");
        std::fs::write(
            dir.join(MARKER_FILE),
            "{\"e3d_version\": \"2\", \"project\": \"手写坏了\"}",
        )
        .unwrap();
        std::fs::write(
            dir.join(PROVENANCE_TXT),
            "RVM 基准文件来源与版本说明\n\nE3D 版本: e3d210\n导出批次: 20261108-e3d21-full\n",
        )
        .unwrap();

        let read = read_marker(&dir).expect("JSON 认不出来时要继续看 PROVENANCE.txt");
        assert_eq!(read.e3d_version, "e3d210");
        assert_eq!(read.read_from.as_deref(), Some(PROVENANCE_TXT));
        assert_eq!(read.batch.as_deref(), Some("20261108-e3d21-full"));
        assert_eq!(
            read.project, None,
            "读到的是 PROVENANCE.txt 那一份，不许把坏 JSON 的字段混进来"
        );

        // 结论是「不一致」，不是「没有标记」——这两句话对使用者的含义完全不同。
        let verdict = check(&dir, Some(&dir), &Ok("e3d31".to_string()));
        assert_eq!(
            verdict.verdict(),
            VersionVerdict::Mismatch {
                baseline: "e3d210".to_string(),
                project: "e3d31".to_string(),
            }
        );

        // 两边都认不出来时仍是「没有标记」，照跑并提示无法校验。
        std::fs::write(dir.join(MARKER_FILE), "{\"e3d_version\": \"2\"}").unwrap();
        std::fs::write(dir.join(PROVENANCE_TXT), "E3D 版本: 2\n").unwrap();
        assert_eq!(read_marker(&dir), None);
        assert_eq!(
            check(&dir, Some(&dir), &Ok("e3d31".to_string())).verdict(),
            VersionVerdict::Unmarked
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// GitHub #169：配置读不出、或写了认不出的值时，项目侧版本是「未知」，不退回默认版本——
    /// 退回默认等于猜，猜错就把一份同版本的基准判成版本错配（或反过来）。没配才用默认：
    /// schema 加载走的也是那一版，那是事实不是猜。
    #[test]
    fn an_unreadable_project_version_is_unknown_not_the_default() {
        assert_eq!(
            project_version_from(Ok(Some("E3D 3.1".to_string()))),
            Ok("e3d31".to_string())
        );
        assert_eq!(project_version_from(Ok(None)), Ok("e3d210".to_string()));
        let unrecognized = project_version_from(Ok(Some("2".to_string()))).unwrap_err();
        assert!(unrecognized.contains("\"2\""), "{unrecognized}");
        let unreadable = project_version_from(Err("DbOption.toml 打不开".to_string())).unwrap_err();
        assert!(unreadable.contains("DbOption.toml 打不开"), "{unreadable}");

        // 基准有标记、项目侧未知：结论是「未知」，既不是一致也不是不一致，不留错配那一笔。
        let dir = temp_dir("project-unknown");
        std::fs::write(dir.join(PROVENANCE_TXT), "E3D 版本: e3d210\n").unwrap();
        let unknown = check(&dir, Some(&dir), &Err("读 DbOption 失败".to_string()));
        assert_eq!(unknown.verdict(), VersionVerdict::ProjectUnknown);
        assert_eq!(unknown.mismatch(), None);
        let notes = unknown.notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("未知") && notes[0].contains("读 DbOption 失败") && !notes[0].contains("不一致"),
            "{notes:?}"
        );

        // 基准也没有标记：仍是「没有标记」那一句，项目侧写「未知」而不是默认版本。
        let empty = temp_dir("project-unknown-unmarked");
        let unmarked = check(&empty, None, &Err("读 DbOption 失败".to_string()));
        assert_eq!(unmarked.verdict(), VersionVerdict::Unmarked);
        let note = unmarked.unmarked_note().expect("没有标记要提示");
        assert!(note.contains("未知") && !note.contains("e3d210"), "{note}");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    /// GitHub #169：`baseline-provenance.json` 解析失败、或版本认不出来时，改看 `PROVENANCE.txt`
    /// 的同时要把这件事说出来——静默跳过的话，人只看到「读的是 PROVENANCE.txt」，不知道 JSON 坏了。
    #[test]
    fn a_broken_json_marker_is_reported_not_skipped_silently() {
        let dir = temp_dir("broken-json");
        std::fs::write(dir.join(MARKER_FILE), "{ 不是 JSON").unwrap();
        std::fs::write(dir.join(PROVENANCE_TXT), "E3D 版本: e3d210\n").unwrap();
        let seen = check(&dir, None, &Ok("e3d210".to_string()));
        assert_eq!(seen.verdict(), VersionVerdict::Match);
        assert_eq!(seen.marker_problems.len(), 1, "{:?}", seen.marker_problems);
        assert!(
            seen.marker_problems[0].contains(MARKER_FILE)
                && seen.marker_problems[0].contains("解析失败")
                && seen.marker_problems[0].contains(PROVENANCE_TXT),
            "{:?}",
            seen.marker_problems
        );
        assert_eq!(seen.notes(), seen.marker_problems, "一致时只剩标记的问题要说");

        std::fs::write(dir.join(MARKER_FILE), "{\"e3d_version\": \"2\"}").unwrap();
        let seen = check(&dir, None, &Ok("e3d210".to_string()));
        assert!(
            seen.marker_problems.len() == 1
                && seen.marker_problems[0].contains("\"2\"")
                && seen.marker_problems[0].contains("认不出"),
            "{:?}",
            seen.marker_problems
        );

        // 没有 JSON 不是问题：旧基准本来就只有 PROVENANCE.txt（或什么都没有）。
        std::fs::remove_file(dir.join(MARKER_FILE)).unwrap();
        assert!(check(&dir, None, &Ok("e3d210".to_string())).marker_problems.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
