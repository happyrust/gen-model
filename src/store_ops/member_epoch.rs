//! 元素写入和模型发布共用的房间归属版本号，与数据在同一事务内递增。

pub(crate) const ROOM_MEMBER_EPOCH_ID: &str = "room_member_epoch:current";

pub(crate) fn render_room_member_epoch_bump() -> String {
    format!("UPSERT {ROOM_MEMBER_EPOCH_ID} SET value = (value?:0) + 1, updated_at = time::now();")
}
