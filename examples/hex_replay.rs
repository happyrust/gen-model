//! 把照片抄回（或从 Hex 弹窗「复制」粘回）的诊断文本还原成字节，供本地复现。
//!
//! 内网现场只能拍照时，按弹窗的拍照模式抄下顶部诊断码与数据行，存成文本文件后：
//!
//! ```powershell
//! cargo run --example hex_replay -- 抄回.txt --out page46.bin
//! Get-Clipboard | cargo run --example hex_replay -- -
//! ```
//!
//! 逐项核对：诊断码 k= 自校验、每行 CRC-8（指出抄错的是哪一行）、偏移接不接得上；抄全了诊断码里
//! `@起点+长度` 那一段时，再拿还原字节的 sha256 前 8 位与 `s=` 对一遍，能查出逐行 CRC 碰巧没拦住的错。
//! 退出码：0 全部对得上；1 有抄错或缺漏（`--out` 照样写出，坏行按抄的写）；2 用法或读写错误。

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use aios_database::data_interface::db_hex_inspect::parse_transcript;
use sha2::{Digest, Sha256};

const USAGE: &str = "用法：hex_replay <抄回的文本文件 | -> [--out <字节输出文件>]";

struct Args {
    input: String,
    out: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut input = None;
    let mut out = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(args.next().ok_or("--out 后面要跟文件路径")?)),
            "-h" | "--help" => return Err(String::new()),
            _ if input.is_none() => input = Some(arg),
            _ => return Err(format!("多余的参数「{arg}」")),
        }
    }
    Ok(Args {
        input: input.ok_or("缺少输入：给文本文件路径，或用 - 从标准输入读")?,
        out,
    })
}

fn read_input(input: &str) -> std::io::Result<String> {
    let mut text = String::new();
    if input == "-" {
        std::io::stdin().read_to_string(&mut text)?;
    } else {
        text = std::fs::read_to_string(input)?;
    }
    // 记事本存的 UTF-8 带 BOM，留着会让第一行的 HX1 认不出来。
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

/// 诊断码里的 `@起点+长度`（都是十六进制）与 `s=` 摘要前 8 位。
fn diag_range(code: &str) -> Option<(u64, u64, String)> {
    let mut range = None;
    let mut sha = None;
    for tok in code.split_whitespace() {
        if let Some(r) = tok.strip_prefix('@') {
            let (start, len) = r.split_once('+')?;
            range = Some((
                u64::from_str_radix(start, 16).ok()?,
                u64::from_str_radix(len, 16).ok()?,
            ));
        } else if let Some(s) = tok.strip_prefix("s=") {
            let s = s.trim();
            if !s.is_empty() {
                sha = Some(s.to_ascii_lowercase());
            }
        }
    }
    let (start, len) = range?;
    Some((start, len, sha?))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let text = match read_input(&args.input) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("读 {} 失败：{e}", args.input);
            return ExitCode::from(2);
        }
    };

    let t = parse_transcript(&text);
    let mut ok = true;

    match (&t.diag_code, t.diag_ok) {
        (Some(code), Some(true)) => println!("诊断码：{code}（自校验对）"),
        (Some(code), Some(false)) => {
            ok = false;
            println!("诊断码：{code}（k= 对不上：这一行有字抄错了）");
        }
        (Some(code), None) => {
            ok = false;
            println!("诊断码：{code}（格式不对，没法自校验）");
        }
        (None, _) => println!("诊断码：没抄（顶部 HX1 开头那一行），核对不了范围与摘要"),
    }

    let Some((start, bytes)) = t.contiguous_bytes() else {
        println!("没有读到数据行：数据行要以 8 位十六进制偏移开头，后面跟两位一组的字节");
        for p in &t.problems {
            println!("  {p}");
        }
        return ExitCode::from(1);
    };

    let bad = t.bad_crc_lines();
    let unchecked = t.lines.iter().filter(|l| l.crc_ok().is_none()).count();
    println!(
        "数据行：{} 行，CRC 对不上 {} 行，没抄 CRC {} 行",
        t.lines.len(),
        bad.len(),
        unchecked
    );
    for l in &bad {
        ok = false;
        println!(
            "  第 {} 行（偏移 {:08x}）：抄的 CRC 是 {:02x}，按抄的字节算出 {:02x}，这一行有字抄错了",
            l.line_no,
            l.offset,
            l.crc_written.unwrap_or_default(),
            l.crc_actual
        );
    }
    for p in &t.problems {
        ok = false;
        println!("  {p}");
    }

    let end = start + bytes.len() as u64;
    let parsed: usize = t.lines.iter().map(|l| l.bytes.len()).sum();
    println!("还原：0x{start:08x}..0x{end:08x}（{} B）", bytes.len());
    if parsed != bytes.len() {
        println!(
            "  偏移断开了，只还原到第一个断点前；后面还有 {} B 没接上",
            parsed - bytes.len()
        );
    }

    if let Some((diag_start, diag_len, diag_sha)) = t.diag_code.as_deref().and_then(diag_range) {
        if start == diag_start && bytes.len() as u64 == diag_len {
            let got = format!("{:x}", Sha256::digest(&bytes));
            if got.starts_with(&diag_sha) {
                println!(
                    "摘要：sha256 前 8 位 {} 与诊断码 s= 一致，还原的字节与现场相同",
                    &got[..8]
                );
            } else {
                ok = false;
                println!(
                    "摘要：sha256 前 8 位 {} 与诊断码 s={diag_sha} 不一致：有抄错，逐行 CRC 没拦住（或错在没抄 CRC 的行）",
                    &got[..8]
                );
            }
        } else {
            ok = false;
            println!(
                "摘要：诊断码范围是 0x{diag_start:08x}+{diag_len} B，抄回的是 0x{start:08x}+{} B，没抄全，不比 sha256",
                bytes.len()
            );
        }
    }

    if let Some(path) = &args.out {
        if let Err(e) = std::fs::write(path, &bytes) {
            eprintln!("写 {} 失败：{e}", path.display());
            return ExitCode::from(2);
        }
        println!(
            "已写出 {} B 到 {}（文件第 0 字节对应现场偏移 0x{start:08x}）",
            bytes.len(),
            path.display()
        );
    }

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
