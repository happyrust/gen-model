//! 模型覆盖的只读新鲜度判据（[`freshness`]）与目录版本核对协调（[`reconcile`]）。

mod freshness;
mod reconcile;

pub use freshness::*;
pub use reconcile::*;

#[cfg(test)]
mod tests;
