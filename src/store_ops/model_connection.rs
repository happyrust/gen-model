//! 模型面另开的连接：读连接池与写道开的都是这一种。只管「怎么连上」，几条、谁用、坏了怎么办由调用方定。

use surrealdb::opt::auth::Root;
use surrealdb::{Surreal, engine::any::Any};

/// 每条读连接的请求通道容量。一条连接同一时刻只有一个读在用，留一点余量给 SDK 自己的保活。
const CHANNEL_CAPACITY: usize = 64;

/// 一条只读连接：与 `aios_core::init_surreal` 同一套连接参数（同一个地址、同样开 AST 载荷、同一个 ns / db、同一个账号），
/// 但不做它后面那两件**写库**的事（灌函数、修 `DB.STYP`）——函数与数据在库里，谁连上去都看得见。
pub(crate) async fn open_connection() -> anyhow::Result<Surreal<Any>> {
    let option = aios_core::get_db_option();
    let db: Surreal<Any> = Surreal::init();
    let config = surrealdb::opt::Config::default().ast_payload();
    db.connect((option.get_version_db_conn_str(), config))
        .with_capacity(CHANNEL_CAPACITY)
        .await?;
    aios_core::ensure_surreal_version(&db).await?;
    db.signin(Root {
        username: option.v_user.clone(),
        password: option.v_password.clone(),
    })
    .await?;
    db.use_ns(&option.surreal_ns)
        .use_db(&option.project_name)
        .await?;
    Ok(db)
}
