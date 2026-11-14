//! 界面：按区块拆开（DASHBOARD-DESIGN 第 15 节）。区块的渲染函数是 `DashApp` 的方法，分散在各文件里。
pub mod controls;
pub mod dialogs;
pub mod fleet;
pub mod format;
pub mod header;
pub mod kpi;
pub mod logs;
pub mod marks;
pub mod services;
pub mod sheets;
pub mod tokens;
#[cfg(feature = "remote")]
pub mod upgrade;
