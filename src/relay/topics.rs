//! 主题与 client id（规范 8.2）。`group_id` / `location` 原样放进去，不改大小写。

pub fn sync_topic(group_id: &str) -> String {
    format!("Sync/E3d/{group_id}")
}

pub fn manifest_prefix(group_id: &str) -> String {
    format!("Sync/E3d/{group_id}/manifest/")
}

pub fn manifest_filter(group_id: &str) -> String {
    format!("Sync/E3d/{group_id}/manifest/+")
}

pub fn manifest_topic(group_id: &str, location: &str) -> String {
    format!("Sync/E3d/{group_id}/manifest/{location}")
}

/// `collab:<group_id>:<location>:pub|sub`
pub fn client_id(group_id: &str, location: &str, role: &str) -> String {
    format!("collab:{group_id}:{location}:{role}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_keep_the_original_case() {
        assert_eq!(sync_topic("Scb-Main"), "Sync/E3d/Scb-Main");
        assert_eq!(
            manifest_topic("Scb-Main", "Site-A"),
            "Sync/E3d/Scb-Main/manifest/Site-A"
        );
        assert_eq!(manifest_filter("Scb-Main"), "Sync/E3d/Scb-Main/manifest/+");
        assert_eq!(
            client_id("Scb-Main", "Site-A", "pub"),
            "collab:Scb-Main:Site-A:pub"
        );
        assert_eq!(
            client_id("Scb-Main", "Site-A", "sub"),
            "collab:Scb-Main:Site-A:sub"
        );
    }
}
