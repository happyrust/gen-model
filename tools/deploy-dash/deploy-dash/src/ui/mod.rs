//! 界面：按区块拆开（DASHBOARD-DESIGN 第 15 节）。区块的渲染函数是 `DashApp` 的方法，分散在各文件里。
//! 依赖 `gpui-kit` 的图形界面子模块仅在开启 `gui` 特性时编译；纯文本格式化 `format` 始终保留。
#[cfg(feature = "gui")]
pub mod controls;
pub mod changelog;
#[cfg(feature = "gui")]
pub mod dialogs;
#[cfg(feature = "gui")]
pub mod fleet;
pub mod format;
#[cfg(feature = "gui")]
pub mod header;
#[cfg(feature = "gui")]
pub mod kpi;
#[cfg(feature = "gui")]
pub mod logs;
#[cfg(feature = "gui")]
pub mod marks;
#[cfg(feature = "gui")]
pub mod services;
#[cfg(feature = "gui")]
pub mod sheets;
#[cfg(feature = "gui")]
pub mod tokens;
#[cfg(all(feature = "gui", feature = "remote"))]
pub mod upgrade;

