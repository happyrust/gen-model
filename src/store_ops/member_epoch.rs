//! 成员行或房间关系写入时，同事务推进房间计数缓存的版本号。
pub(crate) const ROOM_MEMBER_EPOCH_ID: &str = "room_member_epoch:current";

pub(crate) fn render_room_member_epoch_bump() -> String {
    format!("UPSERT {ROOM_MEMBER_EPOCH_ID} SET value = (value?:0) + 1, updated_at = time::now();")
}
