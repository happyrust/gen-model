use std::sync::Once;

pub use aios_mbd::*;

pub fn ensure_host_configs() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        aios_mbd::config::install_config_providers(crate::options::mbd_type_rules, crate::options::mbd_civil);
    });
}
