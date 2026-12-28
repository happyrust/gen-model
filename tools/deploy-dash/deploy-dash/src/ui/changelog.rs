//! 全栈版本与更新说明弹窗：展示监控部署面板（deploy-dash）及各个服务的版本演进与当前运行版本对比。
#[cfg(feature = "gui")]
use gpui_kit::component::button::{Button, ButtonVariants as _};
#[cfg(feature = "gui")]
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
#[cfg(feature = "gui")]
use gpui_kit::*;

#[cfg(feature = "gui")]
use crate::app::DashApp;
use crate::model::{StackSnapshot, Svc};
#[cfg(feature = "gui")]
use crate::ui::tokens::{Tokens, tnum};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompFilter {
    All,
    DeployDash,
    Backend,
    Stack,
    Frontend,
    PlantUi,
    RsServer,
}

impl CompFilter {
    pub const ALL: [CompFilter; 7] = [
        CompFilter::All,
        CompFilter::DeployDash,
        CompFilter::Backend,
        CompFilter::Stack,
        CompFilter::Frontend,
        CompFilter::PlantUi,
        CompFilter::RsServer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CompFilter::All => "全部组件",
            CompFilter::DeployDash => "监控部署面板",
            CompFilter::Backend => "后端 aios-database",
            CompFilter::Stack => "部署入口 stack",
            CompFilter::Frontend => "前端 plant3d-web",
            CompFilter::PlantUi => "三维端 plant-ui",
            CompFilter::RsServer => "中台 rs-server",
        }
    }
}

pub struct ChangelogSection {
    pub comp: CompFilter,
    pub comp_label: &'static str,
    pub version: &'static str,
    pub items: &'static [&'static str],
}

pub struct ChangelogRelease {
    #[allow(dead_code)]
    pub id: &'static str,
    pub date: &'static str,
    pub headline: &'static str,
    pub tag: &'static str,
    pub sections: &'static [ChangelogSection],
}

pub const LATEST_TARGETS: &[(CompFilter, &str, &str)] = &[
    (CompFilter::DeployDash, "监控面板", "1.0.0"),
    (CompFilter::Backend, "后端", "1.0.0"),
    (CompFilter::Stack, "stack 入口", "1.0.0"),
    (CompFilter::Frontend, "前端", "0.6.1"),
    (CompFilter::PlantUi, "plant-ui", "0.6.1"),
    (CompFilter::RsServer, "rs-server", "0.6.1"),
];

pub const RELEASES: &[ChangelogRelease] = &[
    ChangelogRelease {
        id: "2026-12-28-100",
        date: "2026-12-28",
        headline: "gen-model 1.0：统一本仓库组件版本",
        tag: "1.0.0",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控面板与代理",
                version: "1.0.0",
                items: &["面板、代理和内嵌网页统一为 1.0.0。数据迁移与旧库导出仍是独立操作；迁移失败或取消不会自动回滚已提交的操作。"],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "模型后端",
                version: "1.0.0",
                items: &["模型后端版本号调整为 1.0.0。本次版本变更不修改数据库结构，不需要重新生成模型。"],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "部署入口",
                version: "1.0.0",
                items: &["Windows 和 Linux 部署入口同步为 1.0.0，沿用现有 HD、HH 分版规则。"],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-28-062",
        date: "2026-12-28",
        headline: "业务数据迁移、旧库导出与分版打包",
        tag: "0.6.2",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控面板与代理",
                version: "0.6.2",
                items: &[
                    "跨库迁移只接回同一工程的业务数据和校审附件，不覆盖属性、模型、房间和生成状态。缺表时可建表导入，已有表可整表跳过或清空重导。",
                    "预检关系和附件后再确认。清空会删除目标表独有记录；失败或取消不会自动回滚已提交的操作。请先备份目标库和附件，暂停两端写入。",
                    "旧库导出是另一项操作：从新库生成属性、模型和房间的独立旧库镜像。请先用空白隔离库试导。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "模型后端",
                version: "0.6.2",
                items: &[
                    "增量生成按实际落库结果核对模型和目录版本。冷启动后重新检查重挂构件的归属。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "部署入口",
                version: "0.6.2",
                items: &[
                    "Windows 和 Linux 支持按 HD、HH 分版打包，核对后端类型、数据服务分支、提交和版本，防止混装。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-23-hh-061",
        date: "2026-12-23",
        headline: "HH 双平台部署、授权提示和安全停机",
        tag: "HH 0.6.1",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控面板与代理",
                version: "0.6.1",
                items: &["区分工程缺口与写入授权失败。保留已有模型的查看入口。"],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "模型后端",
                version: "0.6.1",
                items: &["随包更新增量回退和冷回读处理，增加对模型同步状态的检查。"],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "部署入口",
                version: "0.6.1",
                items: &["Ubuntu 启动前检查静态资源访问权限，停机可指定等待上限。"],
            },
            ChangelogSection {
                comp: CompFilter::Frontend,
                comp_label: "三维网页",
                version: "0.6.1",
                items: &["取最新时保留几何复装，减少空设备触发的重复加载。"],
            },
            ChangelogSection {
                comp: CompFilter::PlantUi,
                comp_label: "Plant UI",
                version: "0.6.1",
                items: &["同步工作台历史回放和两种渲染后端的网页资源。"],
            },
            ChangelogSection {
                comp: CompFilter::RsServer,
                comp_label: "HH 数据服务",
                version: "0.6.1",
                items: &["在解压后的成品中核对 HH 数据服务版本、提交和工程。"],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-23-hh-060",
        date: "2026-12-23",
        headline: "HH 完整部署包、模型历史和元数据预览",
        tag: "HH 0.6.0",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控面板与代理",
                version: "0.6.0",
                items: &["完整包随附监控面板、代理和升级工具。首次建站时为本地数据库生成随机密码。"],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "模型后端",
                version: "0.6.0",
                items: &["支持分页查询模型历史树，按实际保存记录查看跨库变化。改进单库补算和增量同步的一致性检查。"],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "部署入口",
                version: "0.6.0",
                items: &["Windows 和 Ubuntu 启动脚本保留已配置站点。Ubuntu 初始化核对设计库的模型同步状态。"],
            },
            ChangelogSection {
                comp: CompFilter::Frontend,
                comp_label: "三维网页",
                version: "0.6.0",
                items: &["浏览历史树时可以分批加载子树，回放时保留当前上下文。"],
            },
            ChangelogSection {
                comp: CompFilter::PlantUi,
                comp_label: "Plant UI",
                version: "0.6.0",
                items: &["支持节点全历史、指定时间段回放和三维版本对比。同步更新 WebGL2 和 WebGPU 两种网页资源。"],
            },
            ChangelogSection {
                comp: CompFilter::RsServer,
                comp_label: "HH 数据服务",
                version: "0.6.0",
                items: &["同步 HH 布置密码本和孔洞提资接口说明，显示完整服务版本。外部推送按站点配置平台令牌。"],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-18-deploy-dash-0.2.6",
        date: "2026-12-18",
        headline: "本机网页快速部署与监控面板使用向导",
        tag: "deploy-dash 0.2.6",
        sections: &[ChangelogSection {
            comp: CompFilter::DeployDash,
            comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
            version: "0.2.6 (Web 0.3.16)",
            items: &[
                "在部署电脑上打开监控网页，点「快速部署」配置工程、启动服务。默认支持本机和外网访问，必备数据就绪后自动进入监控部署面板。",
                "在「使用向导」中查看在册房间数、选择设计库，按房间打开 Plant UI 三维模型。已有模型可直接查看，生成新模型前会提示确认库号。",
                "展开「访问不了？检查数据库和服务端口」查看各项端口和状态，可直接进入对应设置与日志。",
            ],
        }],
    },
    ChangelogRelease {
        id: "2026-12-16-deploy-dash-0.2.5",
        date: "2026-12-16",
        headline: "数据管理支持跨库迁移业务数据（#567）",
        tag: "deploy-dash 0.2.5",
        sections: &[ChangelogSection {
            comp: CompFilter::DeployDash,
            comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
            version: "0.2.5 (Web 0.3.15)",
            items: &[
                "在「数据管理 → 数据迁移」用库级只读账号连接源库，目标库沿用当前站点配置。比对两端的表结构和行数，自动排除 PE、属性、模型等 E3D 可重建数据和站点运行状态。",
                "默认仅补齐缺失的记录，可逐表选择整条替换同 ID 记录。目标库独有的记录始终保留。",
                "迁移前请备份目标库并暂停源库写入。在写模式下确认选表和策略，分批写入后可在「任务记录」查看结果。取消或失败时已提交的批次会保留。",
            ],
        }],
    },
    ChangelogRelease {
        id: "2026-12-09-r26",
        date: "2026-12-09",
        headline: "一键初始化逐库进度/跳过与错误账本、全新空库即时写入存储版本、全栈升至 r26",
        tag: "20261209-0.1.66-r26",
        sections: &[
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.66",
                items: &[
                    "全新空库启动即写入 storage_version:current（保留架构元信息且不误盖老库），根治 rs-server 卡住问题；Windows 包采用 LLVM Release 并随 bin/aios_database.pdb 发布。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.18 (Web 0.3.10)",
                items: &[
                    "一键初始化设计数据支持实时进度、单库自动跳过与错误账本，补齐 rs_server 版本门禁；将 deploy-agent 本机后端 HTTP 客户端升级为增量 ChunkedDecoder 根治 10054 断连错误。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.9",
                items: &[
                    "stack.ps1 / stack.sh 一键初始化支持逐库自动跳过与部分完成退出码 7，New-StackRelease.ps1 支持打包 bin/aios_database.pdb，版本号升至 0.5.9。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-08-r25",
        date: "2026-12-08",
        headline: "plant-ui 0.1.21 房间直段截断与 WASM 瘦身至 37.69 MB、全栈版本升至 r25",
        tag: "20261208-0.1.65-r25",
        sections: &[
            ChangelogSection {
                comp: CompFilter::PlantUi,
                comp_label: "plant-ui 三维端 (网页与原生)",
                version: "0.1.21",
                items: &[
                    "房间视图支持按房间截断管道与桥架直段并隐藏房间外直管件，移除设计阶段选择器并接入元数据提取诊断跳转。",
                    "适配 aios_core 0.2.1（e3d-attlib 钉版离线源）并外置常规中文字体，结合 Forge 0.1.8 原生编译使 WASM 由 117.03 MB 缩小至 37.69 MB。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.65",
                items: &[
                    "内嵌最新 plant-ui 0.1.21 网页包与外置字体回退链，同步版本基线至 0.1.65。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.17 (Web 0.3.9)",
                items: &[
                    "桌面端与网页端更新日志与实时版本对照基线同步升级至 20261208-0.1.65-r25。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.8",
                items: &[
                    "stack 入口版本号升至 0.5.8，对齐 aios-database 0.1.65、plant-ui 0.1.21 与 deploy-dash 0.1.17 离线发布基线。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-08-r24",
        date: "2026-12-08",
        headline: "切换属性语义至 attlib.dat、上游依赖全套升版及大工程启动超时与面板状态优化",
        tag: "20261208-0.1.64-r24",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.16 (Web 0.3.8)",
                items: &[
                    "放宽升级空闲等待与代理执行超时，桌面端与网页端更新日志基线同步升级至 20261208-0.1.64-r24。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.64",
                items: &[
                    "属性逻辑语义单一真源切换至 attlib.dat，全套同步依赖仓（aios_core 0.2.1、e3d-attlib 0.1.1、e3d-io 0.9.7、e3d-draft 0.1.1、e3d-model 0.1.42）并优化 project_meta。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.7",
                items: &[
                    "stack 入口版本号升至 0.5.7，放宽大工程启动与版本校验超时并对齐 aios-database 0.1.64 基线。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-07-r23",
        date: "2026-12-07",
        headline: "同库增量排队合并、控制面形式化屏障与 T5/T7 便携及 L2 压测套件验收",
        tag: "20261207-0.1.63-r23",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.15 (Web 0.3.7)",
                items: &[
                    "桌面端与网页端「帮助 / 更新日志」基线与变更明细同步升级至 20261207-0.1.63-r23。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.63",
                items: &[
                    "实现同 dbnum 排队增量事件合并与控制面屏障加固（5/5 BMC、TLA+ 与 effect_order_lock），并修复 aios-py 签名对齐。",
                    "完善窗口根规划与级联目标/模型发布，合入 workspace-hack 编译加速与 OCC 清理，新增 T5/T7 便携与 L2 真机压测套件。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.6",
                items: &[
                    "stack 入口版本号升至 0.5.6，对齐 aios-database 0.1.63 与 deploy-dash 0.1.15 基线。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-06-r22",
        date: "2026-12-06",
        headline: "工作区模块化收口与全仓代码瘦身 21.08%（aios-server 独立拆分与超大模块子模块化）",
        tag: "20261206-0.1.62-r22",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.14 (Web 0.3.6)",
                items: &[
                    "桌面端与网页端「帮助 / 更新日志」基线与变更明细同步升级至 20261206-0.1.62-r22。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.62",
                items: &[
                    "拆出独立服务 crate aios-server，将全部离线探针迁入 tools/aios-probes，并按职责拆分子模块消除超 5,000 行巨型文件。",
                    "完成全仓 Rust 代码净削减 21.08%（-114,865 行），清理退役 legacy 与死代码并收敛规则表与测试夹具，增量检查与探针基准耗时进一步降低。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.5",
                items: &[
                    "stack 入口版本号升至 0.5.5，对齐 aios-database 0.1.62 与 deploy-dash 0.1.14 基线。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-05-r21",
        date: "2026-12-05",
        headline: "工作区 10 个子 crate 拆分合并 schema(v5) 与 PR #522-#529，适配 e3d-io v0.8.0 / e3d-model v0.1.32",
        tag: "20261205-0.1.61-r21",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.13 (Web 0.3.5)",
                items: &[
                    "接入规则校验总览与版本包治理面板，更新日志与实时基线同步升级至 20261205-0.1.61-r21。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.61",
                items: &[
                    "拆出 10 个工作区子 crate 并确立单向无环分层，合并 schema(v5) 与 PR #522-#529 全套规则校验（增量脏锥重算、规则包治理、Waiver DB 与精确复核）。",
                    "适配 e3d-io v0.8.0 与 e3d-model v0.1.32，与 plant3d-web 0.2.13 完成联调与增量更新探针验收。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.4",
                items: &[
                    "stack 入口版本号升至 0.5.4，对齐 aios-database 0.1.61 与 deploy-dash 0.1.13 基线。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-04-r20",
        date: "2026-12-04",
        headline: "SurrealQL 架构 v4 统一收口与版本台账落库，全仓多跳层级查询全面迁移至 tree_idx",
        tag: "20261204-0.1.60-r20",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.12 (Web 0.3.4)",
                items: &[
                    "桌面端与网页端「帮助 / 更新日志」同步升级至 20261204-0.1.60-r20，实时对照后端 0.1.60、面板 0.1.12 与 stack 0.5.3 基线。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.60",
                items: &[
                    "SurrealQL 脚本统一收口至 aios_core/resource/surreal/，新增数据库架构版本号 v4、surreal_schema_meta / surreal_schema_changelog 台账、初始化自检与降级保护。",
                    "全面完成多跳层级查询迁移至 tree_idx：新增 fn::ancestors_with_world / fn::subtree_depth，fn::find_deep_children_type(s) 下推 noun 过滤，fn::ancestor 退为历史版本与兜底备用；覆盖 gen-model 与 aios_core 祖先、子孙、房间、设备及材料表查询。",
                    "修复 preload_generation_root_closure 暂存隔离、can_read_live_index 暂存读门控与 project_hd / project_hh 房间码特性隔离。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.3",
                items: &[
                    "New-StackRelease.ps1 与 Linux CI 打包自动回退读取 vendor/old-aios-core/resource/surreal 权威脚本，并同步对齐 rs-server/resource/surreal 至架构 v4。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Frontend,
                comp_label: "前端 (plant3d-web)",
                version: "0.2.14",
                items: &[
                    "沿用并对齐 plant3d-web v0.2.14（release/v0.2.14 @ 90f8ca296），与 aios-database 0.1.60 及 rs-server 0.2.0 配套打包。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-04-r19",
        date: "2026-12-04",
        headline: "tree_idx 层级索引入库直写与查询迁移（ADR-114），面板工程分组、db-hex 排查与 rs-server 转发测试上线",
        tag: "20261204-0.1.59-r19",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)",
                version: "0.1.11 (Web 0.3.3)",
                items: &[
                    "左侧站点树支持按工程分组并展示异地协同状态，新增「rs-server 转发测试」选择器（Web 端与桌面端同步支持）。",
                    "新增「二进制 Hex 排查」弹窗（BinaryHexModal）与失败记录/当前文件切换排查，支持直连后端 /api/v1/db-hex/... 快照与本地文件对照。",
                    "桌面端与网页端同步提供「更新说明 / 更新日志」汇总弹窗，集中展示监控面板与各服务的版本及变更明细。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.59",
                items: &[
                    "完成层级索引 tree_idx 三步落地（ADR-114）：整库对账建表、随数据窗口增量维护、collect_pe_subtree_refnos 等 5 处层级查询迁移及入库直写同步，common.surql 对齐更新。",
                    "合入空间净空 vertical_nouns、Z 轴重叠折抵与 beyond_max_distance 告警去重，优化批量级联删探针与网格几何清理性能。",
                    "新增 /api/v1/db-hex/... 数据解析失败字节快照排查接口，完善 batch_failure_log、essential_data 与 increment_manager。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.2",
                items: &[
                    "加固 stack.ps1 与 stack-down.cmd 全停流程，补齐 down-all.tests.ps1 与必备数据测试并更新 INSTALL.zh.md。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Frontend,
                comp_label: "前端 (plant3d-web)",
                version: "0.2.14",
                items: &[
                    "沿用并对齐 plant3d-web v0.2.14（release/v0.2.14 @ 90f8ca296），与 aios-database 0.1.59 及 rs-server 0.2.0 配套打包。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-12-02-r15",
        date: "2026-12-02",
        headline: "名称口径接入提资读取清单跳过纯元数据（#135/#136），部署面板「按名称」筛选增强",
        tag: "20261202-0.1.58-r15",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / web-vue)",
                version: "0.1.10 (Web 0.3.2)",
                items: &[
                    "「增量任务 → 按名称」新增规则口径提示，实时展示后端提资读取清单状态或仅跳过时间戳提示。",
                    "「增量任务 → 按名称」新增本页关键字过滤框、仅换号快捷开关与当前页匹配计数。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.58",
                items: &[
                    "接入 rs-server 提资读取清单（PureMetadata::manifest()，#136）：纯元数据属性改动在 name_diff 中判为未修改。",
                    "对齐纯 Rust CSG 内核（manifold-rust，ADR-113）与主线最新几何修复，无外置 C++ / libclang 依赖。",
                ],
            },
        ],
    },
    ChangelogRelease {
        id: "2026-11-30-r12",
        date: "2026-11-30",
        headline: "Ubuntu 24.04 原生离线部署包落定、Linux 面板代理上线与全栈版本号统一升级",
        tag: "20261130-0.1.57-r12",
        sections: &[
            ChangelogSection {
                comp: CompFilter::DeployDash,
                comp_label: "监控部署面板与代理 (deploy-dash / web-vue)",
                version: "0.1.9 (Web 0.3.1)",
                items: &[
                    "新增全栈「更新日志」汇总弹窗（顶栏与页脚双入口），集中展示各子系统版本演进与实时版本对比。",
                    "完成 deploy-dash-agent 的 Linux 原生支持（winsys_unix）与文件锁单实例互斥。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Backend,
                comp_label: "后端 (aios-database / gen-model)",
                version: "0.1.57",
                items: &[
                    "合入 Bevy 0.20 / glam 0.33 升级主线与 release/0.1.56-r11 发布线全部能力，打通 Ubuntu 24.04 原生编译。",
                    "打通 AvevaMarineSample 必备数据 13 库启动自动入库、215 间房常驻空间模型就绪及三维校审全流程接口。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Stack,
                comp_label: "一键部署入口与打包工具 (stack.ps1 / stack.sh)",
                version: "0.5.1",
                items: &[
                    "新增纯 Bash 版 Ubuntu 部署入口 stack.sh 与 pack-release.sh，退出码与状态文件严格对齐 stack.ps1。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::Frontend,
                comp_label: "前端 (plant3d-web)",
                version: "0.2.13",
                items: &[
                    "三维校审与异地协同批注/附件界面对齐新版后端，支持离线包内嵌版本清单 /version.json。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::PlantUi,
                comp_label: "三维端 (plant-ui)",
                version: "0.1.20",
                items: &[
                    "同步接入新版增量更新模型记录批量接口与空间查询优化，提升大模型首屏与增量刷新响应速度。",
                ],
            },
            ChangelogSection {
                comp: CompFilter::RsServer,
                comp_label: "中台服务 (rs-server)",
                version: "0.2.0",
                items: &[
                    "升级校审工作流、异地协同同步接口及权限配置模板，配套部署脚本默认端口与健康检查接口。",
                ],
            },
        ],
    },
];

/// 按组件筛选版本发布记录；`CompFilter::All` 返回全部。
pub fn filter_releases(filter: CompFilter) -> Vec<(&'static ChangelogRelease, Vec<&'static ChangelogSection>)> {
    RELEASES
        .iter()
        .filter_map(|rel| {
            let secs: Vec<&'static ChangelogSection> = rel
                .sections
                .iter()
                .filter(|sec| filter == CompFilter::All || sec.comp == filter)
                .collect();
            if secs.is_empty() { None } else { Some((rel, secs)) }
        })
        .collect()
}

/// 从服务版本字符串中提取 `x.y.z[-suffix]` 语义版本号（对齐 `web-vue` `cleanVer`）。
pub fn clean_ver(raw: &str) -> String {
    let bytes = raw.as_bytes();
    for i in 0..bytes.len() {
        if !bytes[i].is_ascii_digit() {
            continue;
        }
        let mut j = i;
        let mut dots = 0u8;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
            if bytes[j] == b'.' {
                dots += 1;
            }
            j += 1;
        }
        if dots >= 2 {
            while j < bytes.len() && (bytes[j] == b'-' || bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.') {
                j += 1;
            }
            let cand = raw[i..j].trim_end_matches('.');
            let core = cand.split('-').next().unwrap_or(cand);
            let parts: Vec<&str> = core.split('.').collect();
            if parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
                return cand.to_string();
            }
        }
    }
    raw.trim().to_string()
}

/// 从实时快照提取某组件的展示版本号（对齐 `web-vue` `extractLiveBadges`）。
pub fn extract_current_version(snap: Option<&StackSnapshot>, comp: CompFilter) -> String {
    match comp {
        CompFilter::DeployDash => env!("CARGO_PKG_VERSION").to_string(),
        CompFilter::Stack => snap.map(|s| clean_ver(&s.stack_version)).filter(|v| !v.is_empty()).unwrap_or_else(|| "—".to_string()),
        CompFilter::Backend => {
            let from_svc = snap.and_then(|s| s.svc(Svc::Backend)).map(|sv| clean_ver(&sv.version)).filter(|v| !v.is_empty());
            let from_note = snap.map(|s| clean_ver(&s.backend_exe_note)).filter(|v| !v.is_empty());
            from_svc.or(from_note).unwrap_or_else(|| "—".to_string())
        }
        CompFilter::Frontend => snap.and_then(|s| s.svc(Svc::Frontend)).map(|sv| clean_ver(&sv.version)).filter(|v| !v.is_empty()).unwrap_or_else(|| "—".to_string()),
        CompFilter::RsServer => match snap.and_then(|s| s.svc(Svc::RsServer)) {
            Some(sv) if !sv.enabled => "未启用".to_string(),
            Some(sv) => {
                let v = clean_ver(&sv.version);
                if v.is_empty() { "—".to_string() } else { v }
            }
            None => "—".to_string(),
        },
        CompFilter::PlantUi => if snap.is_some() { "随包内嵌".to_string() } else { "—".to_string() },
        CompFilter::All => "—".to_string(),
    }
}

#[cfg(feature = "gui")]
pub struct ChangelogView {
    app: WeakEntity<DashApp>,
    filter: CompFilter,
    _sub: Subscription,
}

#[cfg(feature = "gui")]
impl ChangelogView {
    pub fn new(app: &Entity<DashApp>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(app, |_, _, cx| cx.notify());
        Self { app: app.downgrade(), filter: CompFilter::All, _sub: sub }
    }

    fn current_version(app: &DashApp, comp: CompFilter) -> String {
        extract_current_version(app.st.snapshot.as_ref(), comp)
    }
}

#[cfg(feature = "gui")]
impl Render for ChangelogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(app) = self.app.upgrade() else { return div().into_any_element() };
        let t = Tokens::new(cx);
        let app_ref = app.read(cx);
        let active = self.filter;

        let badges = h_flex().flex_wrap().gap_2().children(LATEST_TARGETS.iter().map(|&(comp, label, latest)| {
            let cur = Self::current_version(app_ref, comp);
            let matched = cur != "—" && cur.starts_with(latest);
            v_flex()
                .px_2p5()
                .py_1p5()
                .rounded(t.radius)
                .border_1()
                .border_color(if matched { t.ok } else { t.line })
                .bg(t.soft)
                .min_w(px(100.))
                .child(div().text_xs().text_color(t.muted).child(label))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).font_features(tnum()).child(cur))
                .child(div().text_xs().text_color(t.muted).font_features(tnum()).child(format!("最新 {latest}")))
        }));

        let tabs = h_flex().flex_wrap().gap_1p5().children(CompFilter::ALL.iter().enumerate().map(|(idx, &c)| {
            let b = Button::new(("cl-tab", idx)).small().label(c.label());
            let b = if active == c { b.primary() } else { b.outline() };
            b.on_click(cx.listener(move |this, _, _, cx| {
                this.filter = c;
                cx.notify();
            }))
        }));

        let entries = filter_releases(active);
        let list = v_flex().id("changelog-body").w_full().max_h(px(460.)).overflow_y_scroll().gap_3().pr_1().children(entries.into_iter().map(|(rel, secs)| {
            v_flex()
                .w_full()
                .gap_2()
                .p_3()
                .rounded(t.radius)
                .border_1()
                .border_color(t.line)
                .bg(t.page)
                .child(
                    h_flex()
                        .justify_between()
                        .items_start()
                        .gap_2()
                        .pb_2()
                        .border_b_1()
                        .border_color(t.line)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(rel.headline))
                                .child(div().text_xs().text_color(t.muted).font_features(tnum()).child(rel.date)),
                        )
                        .child(div().px_2().py_0p5().rounded(t.radius).bg(t.soft).text_xs().font_features(tnum()).child(rel.tag)),
                )
                .children(secs.into_iter().map(|sec| {
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(t.ink2).child(sec.comp_label))
                                .child(div().text_xs().font_features(tnum()).text_color(t.muted).child(sec.version)),
                        )
                        .children(sec.items.iter().map(|item| {
                            div().text_xs().text_color(t.ink).pl_2().child(format!("• {item}"))
                        }))
                }))
        }));

        v_flex()
            .w_full()
            .gap_3()
            .child(badges)
            .child(tabs)
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_releases_keeps_matching_components_only() {
        let all = filter_releases(CompFilter::All);
        assert_eq!(all.len(), RELEASES.len());

        let dash = filter_releases(CompFilter::DeployDash);
        assert!(!dash.is_empty());
        assert!(dash.iter().all(|(_, secs)| secs.iter().all(|s| s.comp == CompFilter::DeployDash)));

        let rs = filter_releases(CompFilter::RsServer);
        assert!(!rs.is_empty());
        assert!(rs.iter().all(|(_, secs)| secs.iter().all(|s| s.comp == CompFilter::RsServer)));
    }

    #[test]
    fn latest_targets_cover_every_component_with_current_versions() {
        assert_eq!(LATEST_TARGETS.len(), 6);
        let latest = &RELEASES[0];
        assert_eq!(latest.tag, env!("CARGO_PKG_VERSION"));
        assert_eq!(latest.sections.len(), 3);
        for section in latest.sections {
            assert_eq!(section.version, latest.tag);
            assert!(LATEST_TARGETS.iter().any(|(c, _, v)| *c == section.comp && *v == section.version));
        }
        assert!(latest.sections[0].items.iter().any(|text| text.contains("不会自动回滚")));
        let by_comp: std::collections::HashMap<_, _> = LATEST_TARGETS.iter().map(|(c, _, v)| (*c as u8, *v)).collect();
        assert_eq!(by_comp.get(&(CompFilter::DeployDash as u8)), Some(&env!("CARGO_PKG_VERSION")));
        assert_eq!(by_comp.get(&(CompFilter::Backend as u8)), Some(&env!("CARGO_PKG_VERSION")));
        assert_eq!(by_comp.get(&(CompFilter::Stack as u8)), Some(&env!("CARGO_PKG_VERSION")));
        assert_eq!(by_comp.get(&(CompFilter::PlantUi as u8)), Some(&"0.6.1"));
        assert_eq!(by_comp.get(&(CompFilter::RsServer as u8)), Some(&"0.6.1"));
    }

    #[test]
    fn clean_ver_and_extract_current_version_handle_prefixed_and_stopped_services() {
        assert_eq!(clean_ver("plant3d-web 0.2.14（nginx）"), "0.2.14");
        assert_eq!(clean_ver("rs-server 0.2.0"), "0.2.0");
        assert_eq!(clean_ver("0.1.62+g32401aa3"), "0.1.62");
        assert_eq!(clean_ver("0.2.12-r7"), "0.2.12-r7");

        use crate::data::StackDriver as _;
        let (tx, rx) = async_channel::unbounded();
        let mut driver = crate::data::mock::MockDriver::new(crate::data::mock::MockOptions {
            start: crate::data::Fixture::RunningHealthy,
            ports: [8009, 8022, 9098, 3100],
            root: String::new(),
        });
        driver.start(tx);
        let mut snap = loop {
            match rx.recv_blocking().expect("mock event") {
                crate::events::UiEvent::Snapshot(s) => break s,
                _ => continue,
            }
        };
        driver.shutdown(false);
        snap.stack_version = "0.5.9".to_string();
        snap.backend_exe_note = "aios-database 0.1.66".to_string();
        for sv in &mut snap.services {
            match sv.svc {
                Svc::Backend => sv.version.clear(),
                Svc::Frontend => sv.version = "plant3d-web 0.2.14（nginx）".to_string(),
                Svc::RsServer => {
                    sv.enabled = false;
                    sv.version.clear();
                }
                _ => {}
            }
        }

        assert_eq!(extract_current_version(Some(&snap), CompFilter::Stack), "0.5.9");
        assert_eq!(extract_current_version(Some(&snap), CompFilter::Backend), "0.1.66");
        assert_eq!(extract_current_version(Some(&snap), CompFilter::Frontend), "0.2.14");
        assert_eq!(extract_current_version(Some(&snap), CompFilter::RsServer), "未启用");

        if let Some(rs) = snap.services.iter_mut().find(|s| s.svc == Svc::RsServer) {
            rs.enabled = true;
            rs.version = "rs-server 0.2.0".to_string();
        }
        assert_eq!(extract_current_version(Some(&snap), CompFilter::RsServer), "0.2.0");
    }
}
