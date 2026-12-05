use std::sync::Once;

use axum::Router;

pub use aios_review::{
    annotation_state, attachments, auth, comments, host, integration, platform, records, schema,
    sync, tasks, users,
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

pub mod db {
    pub use aios_review::db::{
        ReviewPersistence, ReviewPersistenceRefusal, fresh_review_db, refusal_router,
    };

    pub fn review_persistence() -> ReviewPersistence {
        super::ensure_host_hooks();
        aios_review::db::review_persistence()
    }
}

pub fn router() -> Router<super::AppState> {
    ensure_host_hooks();
    aios_review::router::<super::AppState>()
}
