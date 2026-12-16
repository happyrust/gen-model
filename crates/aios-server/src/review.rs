use std::sync::Once;

pub use aios_review::{
    annotation_state, attachments, auth, comments, db, host, integration, platform, records,
    router, schema, sync, tasks, users,
};

fn to_review_auth_config() -> aios_review::host::ReviewAuthConfig {
    let section = aios_database::options::review_auth();
    aios_review::host::ReviewAuthConfig {
        enabled: section.enabled,
        debug_project_id: section.debug_project_id,
        debug_user_id: section.debug_user_id,
        debug_role: section.debug_role,
    }
}

fn to_platform_auth_config() -> aios_review::host::PlatformAuthConfig {
    let section = aios_database::options::platform_auth();
    aios_review::host::PlatformAuthConfig {
        enabled: section.enabled,
        debug_token: section.debug_token,
        review_web_base_url: section.review_web_base_url,
    }
}

fn to_store_mode() -> aios_review::host::StoreMode {
    match aios_database::options::store_mode() {
        aios_database::options::StoreMode::Mem => aios_review::host::StoreMode::mem(),
        aios_database::options::StoreMode::RocksDb => aios_review::host::StoreMode::rocksdb(),
        aios_database::options::StoreMode::SurrealKv => aios_review::host::StoreMode::surrealkv(),
    }
}

pub fn ensure_host_hooks() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        aios_review::host::install_host_hooks(aios_review::host::ReviewHostHooks {
            review_auth: to_review_auth_config,
            platform_auth: to_platform_auth_config,
            review_attachments_dir: aios_database::options::review_attachments_dir,
            store_mode: to_store_mode,
            review_allow_ephemeral_store: aios_database::options::review_allow_ephemeral_store,
        });
    });
}
