//! 面板和中继预检共用的 macOS TCP 监听表。
use crate::proto::PortOwner;
use std::collections::HashMap;
use std::process::{Command, Stdio};

/// 传入端口时只查这一项。lsof 的字段模式保留程序名中的空格，不读取进程参数。
pub fn tcp_listeners(port: Option<u16>) -> HashMap<u16, PortOwner> {
    let filter = port.map_or_else(|| "-iTCP".to_owned(), |p| format!("-iTCP:{p}"));
    let Ok(out) = Command::new("/usr/sbin/lsof")
        .args(["-nP", &filter, "-sTCP:LISTEN", "-Fpcn"])
        .stdin(Stdio::null())
        .output()
    else {
        return HashMap::new();
    };
    parse_listeners(&String::from_utf8_lossy(&out.stdout))
}

fn parse_listeners(text: &str) -> HashMap<u16, PortOwner> {
    let mut ports = HashMap::new();
    let mut pid = None;
    let mut name = "";
    for line in text.lines() {
        if let Some(id) = line.strip_prefix('p') {
            pid = id.parse::<u32>().ok().filter(|id| *id > 0);
            name = "";
        } else if let Some(command) = line.strip_prefix('c') {
            name = command.rsplit('/').next().unwrap_or_default();
        } else if let (Some(pid), Some(address)) = (pid, line.strip_prefix('n')) {
            if let Some(port) = address.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok()) {
                ports.entry(port).or_insert_with(|| PortOwner { pid, name: name.into() });
            }
        }
    }
    ports
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_fields_keep_their_owner() {
        let records = "p7\ncPanel Helper\nf3\nn*:3500\np11\nc/bin/ssh\nn[::]:3501\nn*:3500\npx\nn*:3502\np12\nn*:3503\n";
        let owners = parse_listeners(records);
        assert_eq!(owners.len(), 3);
        assert_eq!(owners[&3500].pid, 7);
        assert_eq!(owners[&3500].name, "Panel Helper");
        assert_eq!(owners[&3501].pid, 11);
        assert_eq!(owners[&3501].name, "ssh");
        assert!(owners[&3503].name.is_empty());
    }
}
