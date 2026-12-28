// 全栈各组件版本与更新日志汇总数据及筛选纯逻辑（供 ChangelogModal 渲染与单测验证）。

export interface StatusServiceLike {
  name?: string;
  enabled?: boolean;
  version?: string | null;
  [key: string]: unknown;
}

export interface StatusSnapshotLike {
  agent_version?: string | null;
  backend_exe_note?: string | null;
  stack?: { version?: string | null; [key: string]: unknown } | null;
  services?: StatusServiceLike[] | null;
  [key: string]: unknown;
}

export type ChangelogCompId = 'all' | 'stack' | 'deploy-dash' | 'backend' | 'frontend' | 'plant-ui' | 'rs-server';

export interface ChangelogCompTab {
  id: ChangelogCompId;
  label: string;
  latestVersion: string;
}

export interface ChangelogSection {
  comp: Exclude<ChangelogCompId, 'all'>;
  compLabel: string;
  version: string;
  items: string[];
}

export interface ChangelogRelease {
  id: string;
  date: string;
  headline: string;
  tag: string;
  sections: ChangelogSection[];
}

export interface LiveCompBadge {
  comp: Exclude<ChangelogCompId, 'all'>;
  label: string;
  current: string;
  latest: string;
  upToDate: boolean;
}

export const CHANGELOG_TABS: readonly ChangelogCompTab[] = [
  { id: 'all', label: '全部组件', latestVersion: 'deploy-dash 1.0.0' },
  { id: 'deploy-dash', label: '部署面板', latestVersion: '1.0.0' },
  { id: 'backend', label: '后端 aios-database', latestVersion: '1.0.0' },
  { id: 'stack', label: '部署入口 stack', latestVersion: '1.0.0' },
  { id: 'frontend', label: '前端 plant3d-web', latestVersion: '0.6.1' },
  { id: 'plant-ui', label: '三维端 plant-ui', latestVersion: '0.6.1' },
  { id: 'rs-server', label: '中台 rs-server', latestVersion: '0.6.1' }
];

export const CHANGELOG_RELEASES: readonly ChangelogRelease[] = [
  {
    id: '2026-12-28-100',
    date: '2026-12-28',
    headline: 'gen-model 1.0：统一本仓库组件版本',
    tag: '1.0.0',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '监控面板与代理',
        version: '1.0.0',
        items: ['面板、代理和内嵌网页统一为 1.0.0。数据迁移与旧库导出仍是独立操作；迁移失败或取消不会自动回滚已提交的操作。']
      },
      {
        comp: 'backend',
        compLabel: '模型后端',
        version: '1.0.0',
        items: ['模型后端版本号调整为 1.0.0。本次版本变更不修改数据库结构，不需要重新生成模型。']
      },
      {
        comp: 'stack',
        compLabel: '部署入口',
        version: '1.0.0',
        items: ['Windows 和 Linux 部署入口同步为 1.0.0，沿用现有 HD、HH 分版规则。']
      }
    ]
  },
  {
    id: '2026-12-28-062',
    date: '2026-12-28',
    headline: '业务数据迁移、旧库导出与分版打包',
    tag: '0.6.2',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '监控面板与代理',
        version: '0.6.2',
        items: [
          '跨库迁移只接回同一工程的业务数据和校审附件，不覆盖属性、模型、房间和生成状态。缺表时可建表导入，已有表可整表跳过或清空重导。',
          '预检关系和附件后再确认。清空会删除目标表独有记录；失败或取消不会自动回滚已提交的操作。请先备份目标库和附件，暂停两端写入。',
          '旧库导出是另一项操作：从新库生成属性、模型和房间的独立旧库镜像。请先用空白隔离库试导。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '模型后端',
        version: '0.6.2',
        items: [
          '增量生成按实际落库结果核对模型和目录版本。冷启动后重新检查重挂构件的归属。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '部署入口',
        version: '0.6.2',
        items: [
          'Windows 和 Linux 支持按 HD、HH 分版打包，核对后端类型、数据服务分支、提交和版本，防止混装。'
        ]
      }
    ]
  },
  {
    id: '2026-12-23-hh-061',
    date: '2026-12-23',
    headline: 'HH 双平台部署、授权提示和安全停机',
    tag: 'HH 0.6.1',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '监控面板与代理',
        version: '0.6.1',
        items: ['区分工程缺口与写入授权失败。保留已有模型的查看入口。']
      },
      {
        comp: 'backend',
        compLabel: '模型后端',
        version: '0.6.1',
        items: ['随包更新增量回退和冷回读处理，增加对模型同步状态的检查。']
      },
      {
        comp: 'stack',
        compLabel: '部署入口',
        version: '0.6.1',
        items: ['Ubuntu 启动前检查静态资源访问权限，停机可指定等待上限。']
      },
      {
        comp: 'frontend',
        compLabel: '三维网页',
        version: '0.6.1',
        items: ['取最新时保留几何复装，减少空设备触发的重复加载。']
      },
      {
        comp: 'plant-ui',
        compLabel: 'Plant UI',
        version: '0.6.1',
        items: ['同步工作台历史回放和两种渲染后端的网页资源。']
      },
      {
        comp: 'rs-server',
        compLabel: 'HH 数据服务',
        version: '0.6.1',
        items: ['在解压后的成品中核对 HH 数据服务版本、提交和工程。']
      }
    ]
  },
  {
    id: '2026-12-23-hh-060',
    date: '2026-12-23',
    headline: 'HH 完整部署包、模型历史和元数据预览',
    tag: 'HH 0.6.0',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '监控面板与代理',
        version: '0.6.0',
        items: ['完整包随附监控面板、代理和升级工具。首次建站时为本地数据库生成随机密码。']
      },
      {
        comp: 'backend',
        compLabel: '模型后端',
        version: '0.6.0',
        items: ['支持分页查询模型历史树，按实际保存记录查看跨库变化。改进单库补算和增量同步的一致性检查。']
      },
      {
        comp: 'stack',
        compLabel: '部署入口',
        version: '0.6.0',
        items: ['Windows 和 Ubuntu 启动脚本保留已配置站点。Ubuntu 初始化核对设计库的模型同步状态。']
      },
      {
        comp: 'frontend',
        compLabel: '三维网页',
        version: '0.6.0',
        items: ['浏览历史树时可以分批加载子树，回放时保留当前上下文。']
      },
      {
        comp: 'plant-ui',
        compLabel: 'Plant UI',
        version: '0.6.0',
        items: ['支持节点全历史、指定时间段回放和三维版本对比。同步更新 WebGL2 和 WebGPU 两种网页资源。']
      },
      {
        comp: 'rs-server',
        compLabel: 'HH 数据服务',
        version: '0.6.0',
        items: ['同步 HH 布置密码本和孔洞提资接口说明，显示完整服务版本。外部推送按站点配置平台令牌。']
      }
    ]
  },
  {
    id: '2026-12-18-deploy-dash-0.2.6',
    date: '2026-12-18',
    headline: '网页快速部署、外网访问和元数据验收',
    tag: 'deploy-dash 0.2.6',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.2.6 (Web 0.3.16)',
        items: [
          '工程部署在本机，默认本机和外网可访问。必备数据就绪后自动进入监控部署面板。',
          '在「使用向导」中查看房间数、选库生成模型，进入「元数据验收」比对元数据预览与 Plant UI 三维数据接口。',
          '展开「访问不了？检查数据库和服务端口」查看各项端口和状态，可直接进入对应设置与日志。'
        ]
      }
    ]
  },
  {
    id: '2026-12-16-deploy-dash-0.2.5',
    date: '2026-12-16',
    headline: '数据管理支持跨库迁移业务数据（#567）',
    tag: 'deploy-dash 0.2.5',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '监控部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.2.5 (Web 0.3.15)',
        items: [
          '在「数据管理 → 数据迁移」用库级只读账号连接源库，目标库沿用当前站点配置。比对两端的表结构和行数，自动排除 PE、属性、模型等 E3D 可重建数据和站点运行状态。',
          '默认仅补齐缺失的记录，可逐表选择整条替换同 ID 记录。目标库独有的记录始终保留。',
          '迁移前请备份目标库并暂停源库写入。在写模式下确认选表和策略，分批写入后可在「任务记录」查看结果。取消或失败时已提交的批次会保留。'
        ]
      }
    ]
  },
  {
    id: '2026-12-09-r26',
    date: '2026-12-09',
    headline: '一键初始化逐库进度/跳过与错误账本、全新空库即时写入存储版本、全栈升至 r26',
    tag: '20261209-0.1.66-r26',
    sections: [
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.66',
        items: [
          '全新空库启动即写入 `storage_version:current`（保留架构元信息且不误盖老库），根治 `rs-server` 卡住问题；Windows 包采用 LLVM Release 并随 `bin/aios_database.pdb` 发布。'
        ]
      },
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.18 (Web 0.3.10)',
        items: [
          '一键初始化设计数据支持实时进度、单库自动跳过与错误账本，补齐 `rs_server` 版本门禁；将 `deploy-agent` 本机后端 HTTP 客户端升级为增量 `ChunkedDecoder` 根治 10054 断连错误。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.9',
        items: [
          '`stack.ps1` / `stack.sh` 一键初始化支持逐库自动跳过与部分完成退出码 `7`，`New-StackRelease.ps1` 支持打包 `bin/aios_database.pdb`，版本号升至 `0.5.9`。'
        ]
      }
    ]
  },
  {
    id: '2026-12-08-r25',
    date: '2026-12-08',
    headline: 'plant-ui 0.1.21 房间直段截断与 WASM 瘦身至 37.69 MB、全栈版本升至 r25',
    tag: '20261208-0.1.65-r25',
    sections: [
      {
        comp: 'plant-ui',
        compLabel: 'plant-ui 三维端 (网页与原生)',
        version: '0.1.21',
        items: [
          '房间视图支持按房间截断管道与桥架直段并隐藏房间外直管件，移除设计阶段选择器并接入元数据提取诊断跳转。',
          '适配 `aios_core 0.2.1`（`e3d-attlib` 钉版离线源）并外置常规中文字体，结合 Forge 0.1.8 原生编译使 WASM 由 117.03 MB 缩小至 37.69 MB。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.65',
        items: [
          '内嵌最新 `plant-ui 0.1.21` 网页包与外置字体回退链，同步版本基线至 `0.1.65`。'
        ]
      },
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.17 (Web 0.3.9)',
        items: [
          '顶栏与页脚「帮助 / 更新日志」基线同步升级至 `20261208-0.1.65-r25`。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.8',
        items: [
          '`stack` 入口版本号升至 `0.5.8`，对齐 `aios-database 0.1.65`、`plant-ui 0.1.21` 与 `deploy-dash 0.1.17` 离线发布基线。'
        ]
      }
    ]
  },
  {
    id: '2026-12-08-r24',
    date: '2026-12-08',
    headline: '切换属性语义至 attlib.dat、上游依赖全套升版及大工程启动超时与面板状态优化',
    tag: '20261208-0.1.64-r24',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.16 (Web 0.3.8)',
        items: [
          '放宽升级空闲等待与代理执行超时，顶栏与页脚「帮助 / 更新日志」基线同步升级至 `20261208-0.1.64-r24`。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.64',
        items: [
          '属性逻辑语义单一真源切换至 `attlib.dat`，全套同步依赖仓（`aios_core` 0.2.1、`e3d-attlib` 0.1.1、`e3d-io` 0.9.7、`e3d-draft` 0.1.1、`e3d-model` 0.1.42）并优化 `project_meta`。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.7',
        items: [
          '`stack` 入口版本号升至 `0.5.7`，放宽大工程启动与版本校验超时并对齐 `aios-database 0.1.64` 基线。'
        ]
      }
    ]
  },
  {
    id: '2026-12-07-r23',
    date: '2026-12-07',
    headline: '同库增量排队合并、控制面形式化屏障与 T5/T7 便携及 L2 压测套件验收',
    tag: '20261207-0.1.63-r23',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.15 (Web 0.3.7)',
        items: [
          '顶栏与页脚「帮助 / 更新日志」基线与变更明细同步升级至 `20261207-0.1.63-r23`。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.63',
        items: [
          '实现同 `dbnum` 排队增量事件合并与控制面屏障加固（5/5 BMC、TLA+ 与 `effect_order_lock`），并修复 `aios-py` 签名对齐。',
          '完善窗口根规划与级联目标/模型发布，合入 `aios-workspace-hack` 编译加速与 OCC 清理，新增 T5/T7 便携与 L2 真机压测套件。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.6',
        items: [
          '`stack` 入口版本号升至 `0.5.6`，对齐 `aios-database 0.1.63` 与 `deploy-dash 0.1.15` 基线。'
        ]
      }
    ]
  },
  {
    id: '2026-12-06-r22',
    date: '2026-12-06',
    headline: '工作区模块化收口与全仓代码瘦身 21.08%（aios-server 独立拆分与超大模块子模块化）',
    tag: '20261206-0.1.62-r22',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.14 (Web 0.3.6)',
        items: [
          '顶栏与页脚「帮助 / 更新日志」基线与变更明细同步升级至 `20261206-0.1.62-r22`。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.62',
        items: [
          '拆出独立服务 crate `aios-server`，将全部离线探针迁入 `tools/aios-probes`，并按职责拆分子模块消除超 5,000 行巨型文件。',
          '完成全仓 Rust 代码净削减 21.08%（-114,865 行），清理退役 legacy 与死代码并收敛规则表与测试夹具，增量检查与探针基准耗时进一步降低。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.5',
        items: [
          '`stack` 入口版本号升至 `0.5.5`，对齐 `aios-database 0.1.62` 与 `deploy-dash 0.1.14` 基线。'
        ]
      }
    ]
  },
  {
    id: '2026-12-05-r21',
    date: '2026-12-05',
    headline: '工作区 10 个子 crate 拆分合并 schema(v5) 与 PR #522-#529，适配 e3d-io v0.8.0 / e3d-model v0.1.32',
    tag: '20261205-0.1.61-r21',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.13 (Web 0.3.5)',
        items: [
          '接入规则校验总览与版本包治理面板，更新日志与实时基线同步升级至 `20261205-0.1.61-r21`。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.61',
        items: [
          '拆出 10 个工作区子 crate 并确立单向无环分层，合并 `schema(v5)` 与 PR #522-#529 全套规则校验（增量脏锥重算、规则包治理、Waiver DB 与精确复核）。',
          '适配 `e3d-io` v0.8.0 与 `e3d-model` v0.1.32，与 `plant3d-web` 0.2.13 完成联调与增量更新探针验收。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.4',
        items: [
          '`stack` 入口版本号升至 `0.5.4`，对齐 `aios-database 0.1.61` 与 `deploy-dash 0.1.13` 基线。'
        ]
      }
    ]
  },
  {
    id: '2026-12-04-r20',
    date: '2026-12-04',
    headline: 'SurrealQL 架构 v4 统一收口与版本台账落库，全仓多跳层级查询全面迁移至 tree_idx',
    tag: '20261204-0.1.60-r20',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.12 (Web 0.3.4)',
        items: [
          '顶栏与页脚「帮助 / 更新日志」基线与变更明细同步升级至 `20261204-0.1.60-r20`，实时核对后端 `0.1.60`、面板 `0.1.12` 与 `stack 0.5.3`。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.60',
        items: [
          'SurrealQL 脚本统一收口至 `aios_core/resource/surreal/`，新增数据库架构版本号 `v4`、`surreal_schema_meta` / `surreal_schema_changelog` 台账、初始化自检与降级保护。',
          '全面完成多跳层级查询迁移至 `tree_idx`：新增 `fn::ancestors_with_world` / `fn::subtree_depth`，`fn::find_deep_children_type(s)` 下推 `noun` 过滤，`fn::ancestor` 退为历史版本与兜底备用；覆盖 `gen-model` 与 `aios_core` 祖先、子孙、房间、设备及材料表查询。',
          '修复 `preload_generation_root_closure` 暂存隔离、`can_read_live_index` 暂存读门控与 `project_hd` / `project_hh` 房间码特性隔离。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.3',
        items: [
          '`New-StackRelease.ps1` 与 Linux CI 打包自动回退读取 `vendor/old-aios-core/resource/surreal` 权威脚本，并同步对齐 `rs-server/resource/surreal` 至架构 v4。'
        ]
      },
      {
        comp: 'frontend',
        compLabel: '前端 (plant3d-web)',
        version: '0.2.14',
        items: [
          '沿用并对齐 `plant3d-web` v0.2.14（`release/v0.2.14 @ 90f8ca296`），与 `aios-database` `0.1.60` 及 `rs-server` `0.2.0` 配套打包。'
        ]
      }
    ]
  },
  {
    id: '2026-12-04-r19',
    date: '2026-12-04',
    headline: 'tree_idx 层级索引入库直写与查询迁移（ADR-114），面板工程分组、db-hex 排查与 rs-server 转发测试上线',
    tag: '20261204-0.1.59-r19',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / deploy-agent / web-vue)',
        version: '0.1.11 (Web 0.3.3)',
        items: [
          '左侧站点树支持按工程分组并展示异地协同状态，新增「rs-server 转发测试」选择器（Web 端与桌面端同步支持）。',
          '新增「二进制 Hex 排查」弹窗（BinaryHexModal）与失败记录/当前文件切换排查，支持直连后端 `/api/v1/db-hex/...` 快照与本地文件对照。',
          '顶栏与页脚更新日志入口升级为「帮助 / 更新日志」，汇总展示全栈最新基线版本与变更明细。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.59',
        items: [
          '完成层级索引 `tree_idx` 三步落地（ADR-114）：整库对账建表、随数据窗口增量维护、`collect_pe_subtree_refnos` 等 5 处层级查询迁移及入库直写同步，`common.surql` 对齐更新。',
          '合入空间净空 `vertical_nouns`、Z 轴重叠折抵与 `beyond_max_distance` 告警去重，优化批量级联删探针与网格几何清理性能。',
          '新增 `/api/v1/db-hex/...` 数据解析失败字节快照排查接口，完善 `batch_failure_log`、`essential_data` 与 `increment_manager`。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.2',
        items: [
          '加固 `stack.ps1` 与 `stack-down.cmd` 全停流程，补齐 `down-all.tests.ps1` 与必备数据测试并更新 `INSTALL.zh.md`。'
        ]
      },
      {
        comp: 'frontend',
        compLabel: '前端 (plant3d-web)',
        version: '0.2.14',
        items: [
          '沿用并对齐 `plant3d-web` v0.2.14（`release/v0.2.14 @ 90f8ca296`），与 `aios-database` `0.1.59` 及 `rs-server` `0.2.0` 配套打包。'
        ]
      }
    ]
  },
  {
    id: '2026-12-02-r15',
    date: '2026-12-02',
    headline: '名称口径接入提资读取清单跳过纯元数据（#135/#136），部署面板「按名称」筛选增强',
    tag: '20261202-0.1.58-r15',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / web-vue)',
        version: '0.1.10 (Web 0.3.2)',
        items: [
          '「增量任务 → 按名称」新增规则口径提示行 `#qn-rules`，实时展示后端提资读取清单状态（`pure_metadata: manifest` 与 `happyrust/rs-server@commit`）或仅跳过时间戳提示。',
          '「增量任务 → 按名称」新增本页关键字过滤框（按名称、类型、参考号、所属单元、变化摘要过滤）、`仅换号` 快捷开关与当前页匹配计数，可跨类别芯片切换保留过滤。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.58',
        items: [
          '接入 rs-server 提资读取清单（`PureMetadata::manifest()`，#136）：仅修改非几何、非提资的纯元数据属性（如 `FUNC`）在 `name_diff` 中判为未修改，改 `DESC` 等提资字段仍判为修改。',
          '对齐纯 Rust CSG 内核（manifold-rust，ADR-113）与主线最新几何修复，无外置 C++ / libclang 依赖。'
        ]
      }
    ]
  },
  {
    id: '2026-11-30-r12',
    date: '2026-11-30',
    headline: 'Ubuntu 24.04 原生离线部署包落定、Linux 面板代理上线与全栈版本号统一升级',
    tag: '20261130-0.1.57-r12',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash / web-vue)',
        version: '0.1.9 (Web 0.3.1)',
        items: [
          '新增全栈「更新日志」汇总弹窗（顶栏与页脚双入口）：集中展示各子系统版本演进，并实时比对当前连接站点的运行版本与目标版本。',
          '完成 deploy-dash-agent 的 Linux 原生支持（winsys_unix）：读 /proc 与 ss/df/date 采集进程 CPU、常驻内存、监听端口归属与挂载点磁盘容量，编译为 x86_64 静态 musl 程序。',
          '补齐非 Windows 平台安全与互斥闭环：agent.token 自动设为 0600 仅属主可读写，按安装根与会话双锁文件 flock 实现单实例互斥，try_lock 探测 stack.sh 的 run/stack.lock。',
          'Linux 下单服务启停直接调用 stack.sh start / stop / restart，守护进程（Spec 045）在 Ubuntu 24.04 真机实测可自动拉起异常退出的服务。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database / gen-model)',
        version: '0.1.57',
        items: [
          '合入 Bevy 0.20 / glam 0.33 升级主线与 release/0.1.56-r11 发布线全部能力，打通 Ubuntu 24.04 (x86_64-unknown-linux-gnu) 原生 Release 编译与跨平台 CI 门禁。',
          '合入 e3d-io 分组写入 GPRFTY 显式整数支持与 e3d-model 主线共面/重合面对消及属性编码等价判据（#93、#369）。',
          '在 Ubuntu 24.04 独立并排实例上跑通 AvevaMarineSample 必备数据 13 库启动自动入库、215 间房常驻空间模型就绪，以及 /api/v1/node/model-status 与三维校审全流程接口。'
        ]
      },
      {
        comp: 'stack',
        compLabel: '一键部署入口与打包工具 (stack.ps1 / stack.sh)',
        version: '0.5.1',
        items: [
          '新增纯 Bash 版 Ubuntu 部署入口 stack.sh（不依赖 PowerShell），支持 doctor / up / down / status (-Json) / smoke 与 start / stop / restart 单服务起停，退出码与状态文件严格对齐 stack.ps1。',
          'stack.sh up 支持等待必备数据（SYST 等）启动入库与超时判据，stop / down 在后端忙时默认拒停（退出码 6）并支持 -Force 强停；90 项函数级自测全绿。',
          'pack-release.sh 支持按指定后端版本、提交号与新版前端产物组装正式 tar.gz 离线包，逐文件校验 SHA-256、校验可执行位并生成完整 release.json 清单。'
        ]
      },
      {
        comp: 'frontend',
        compLabel: '三维校审与查看器前端 (plant3d-web)',
        version: '0.2.13',
        items: [
          '合入 #210 三维校审四处修复：回放后的已确认批注和测量不再误判为「有未确认修改」；嵌入页单据不在退回列表时不再误跳到其他退回单。',
          '离线与线上部署补齐 Zrimo 旧版 .doc 转换 worker 静态资源（消除预览崩溃 404），发布切换改为传完再原子切换目录消除部署瞬时白屏。',
          '在 Ubuntu 24.04 新部署栈上通过外部流程模式三维校审全套真机验收：SMOKE (2/2)、TC1 正向全通 (20/20)、TC2 驳回闭环 (33/33)、RESAVE 二次保存与 409 拦截 (23/23)。'
        ]
      },
      {
        comp: 'plant-ui',
        compLabel: '三维端与内嵌网页 (plant-ui)',
        version: '0.1.20',
        items: [
          '新增视口渲染统计面板：实时显示显卡信息、帧率、三角形与相机可见网格实例计数（排除视野外原点模型误计）。',
          '修复树视图点选定位时受滚动区物理惯性干扰未滚到目标行的回归问题。'
        ]
      },
      {
        comp: 'rs-server',
        compLabel: '协同与中台服务 (rs-server)',
        version: '0.2.1',
        items: [
          '新增结构化启动配置摘要、HTTP 访问日志与 BRAN 预览提取全链路漏斗 / 0 实例原因诊断日志。',
          '统一数据中心提资错误契约，补齐 MGMT_THR_DIM_MOD 房间号与内嵌构建提交号元数据。'
        ]
      }
    ]
  },
  {
    id: '2026-11-28-r11',
    date: '2026-11-28',
    headline: '0.1.56-r11 统一离线发布包与 Vue 面板 0.1.8 全量收口',
    tag: '20261128-0.1.56-r11',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash)',
        version: '0.1.8',
        items: [
          '合入 ADR-110 必备数据启动入库状态展示与队列放行提示，修复日志脱敏误伤「密码本」字样的问题并支持日志一键复制。',
          '数据管理写模式审计补齐 PASS / PASEXT / LCKPSW 等 E3D 口令属性脱敏（#403），走查基线全面去除内网真实 IP（#404）。',
          '面板配置页与代理支持读写 rs-server 的布置平台库与 MySQL 连接参数。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database)',
        version: '0.1.56',
        items: [
          '统一合入项目管理页后端接口（ADR-108 `/api/v1/project/meta*`）、必备数据启动必做与自动重试（ADR-107/110），修复全新空库早期写 pe 导致 storage_version 漏写。',
          '修复 SurrealDB 2.1.4 在复合索引 `pe_dbnum_noun` 上带过滤条件计数偏大与排序分页重漏行问题（#391、#394、#398、#400）。',
          '合入 PBS 树重建与逐层读取接口及顶层构件根收敛。'
        ]
      },
      {
        comp: 'frontend',
        compLabel: '三维前端 (plant3d-web)',
        version: '0.2.12-r7',
        items: [
          '上线 PBS 树页签（眼睛显隐、多选、右键聚焦/隔离/加载模型、关联房间查看）与近距裁剪修复（#191）。',
          '支持库内核对结果按构件查看与按 refno 直查（gen-model#128）。'
        ]
      },
      {
        comp: 'plant-ui',
        compLabel: '三维端与网页版 (plant-ui)',
        version: '0.1.19',
        items: [
          '合入 PBS 树交互、房间树联动跳转与空房过滤优化（#19、#20、#22、#23、#24）。'
        ]
      }
    ]
  },
  {
    id: '2026-11-26-spec048',
    date: '2026-11-26',
    headline: '部署面板默认切换至 Vue 3 单文件架构，新增项目管理页与数据管理页',
    tag: 'Spec 048 / ADR-106~109',
    sections: [
      {
        comp: 'deploy-dash',
        compLabel: '部署面板与代理 (deploy-dash)',
        version: '0.1.7',
        items: [
          '内嵌网页切换为 Vue 3 + Pinia 单文件构建产物（ADR-106），通过确定性双构建门禁 gate.mjs 保障零外部请求与逐字节可复现。',
          '新增「项目管理」页（ADR-108）：查看必备数据库状态表、按类型浏览搜索元素属性、支持手动重新初始化必备库。',
          '新增「数据管理」页（ADR-109）：经代理由只读账号浏览站点 SurrealDB 表结构与记录、CodeMirror 6 执行 SurrealQL 查询，受控写模式全量记入审计日志。'
        ]
      },
      {
        comp: 'backend',
        compLabel: '后端 (aios-database)',
        version: '0.1.55',
        items: [
          '房间树空房展示优化与空房过滤（v0.1.55），部署面板房间规则热配置与预览（v0.1.54）。',
          '房间重新初始化改为先清后建、持久化回执与启动自动补齐（v0.1.47–0.1.53）。'
        ]
      }
    ]
  }
];

function cleanVer(raw: string | undefined | null): string {
  if (!raw) return '';
  const m = /(\d+\.\d+\.\d+(?:-[A-Za-z0-9.]+)?)/.exec(String(raw));
  return m ? m[1] : String(raw).trim();
}

export function extractLiveBadges(st: StatusSnapshotLike | null | undefined): LiveCompBadge[] {
  const svcs: StatusServiceLike[] = (st && st.services) || [];
  const findSvc = (name: string): StatusServiceLike | undefined => svcs.find((s: StatusServiceLike) => s.name === name);
  const beVer = cleanVer(findSvc('backend')?.version) || cleanVer(st?.backend_exe_note);
  const feVer = cleanVer(findSvc('frontend')?.version);
  const rsSvc = findSvc('rs_server');
  const rsVer = rsSvc && rsSvc.enabled === false ? '未启用' : cleanVer(rsSvc?.version);
  const agentVer = cleanVer(st?.agent_version);
  const stackVer = cleanVer(st?.stack?.version);

  const latestOf = (id: Exclude<ChangelogCompId, 'all'>): string =>
    CHANGELOG_TABS.find((t) => t.id === id)?.latestVersion || '';
  const isVersionUpToDate = (current: string, latest: string): boolean => {
    if (!current || !latest || current === '—' || current === '未启用') return false;
    return current === latest || current.startsWith(`${latest}-`) || current.startsWith(`${latest}+`);
  };
  const rows: Array<{ comp: Exclude<ChangelogCompId, 'all'>; label: string; current: string; latest: string }> = [
    { comp: 'deploy-dash', label: '面板代理', current: agentVer, latest: latestOf('deploy-dash') },
    { comp: 'backend', label: '后端', current: beVer, latest: latestOf('backend') },
    { comp: 'stack', label: 'stack 入口', current: stackVer, latest: latestOf('stack') },
    { comp: 'frontend', label: '前端', current: feVer, latest: latestOf('frontend') },
    { comp: 'plant-ui', label: 'plant-ui', current: st ? '随包内嵌' : '', latest: latestOf('plant-ui') },
    { comp: 'rs-server', label: 'rs-server', current: rsVer, latest: latestOf('rs-server') }
  ];

  return rows.map((r) => ({
    ...r,
    current: r.current || '—',
    upToDate: isVersionUpToDate(r.current, r.latest)
  }));
}

export function filterChangelogReleases(
  releases: readonly ChangelogRelease[],
  comp: ChangelogCompId,
  keyword: string
): ChangelogRelease[] {
  const q = keyword.trim().toLowerCase();
  const out: ChangelogRelease[] = [];
  for (const rel of releases) {
    const relHit = !q || rel.headline.toLowerCase().includes(q) || rel.tag.toLowerCase().includes(q) || rel.date.includes(q);
    const sections: ChangelogSection[] = [];
    for (const sec of rel.sections) {
      if (comp !== 'all' && sec.comp !== comp) continue;
      if (!q || relHit || sec.compLabel.toLowerCase().includes(q) || sec.version.toLowerCase().includes(q)) {
        sections.push(sec);
      } else {
        const items = sec.items.filter((it) => it.toLowerCase().includes(q));
        if (items.length > 0) sections.push({ ...sec, items });
      }
    }
    if (sections.length > 0) {
      out.push({ ...rel, sections });
    }
  }
  return out;
}
