//! 合并日志区（DASHBOARD-DESIGN 第 8 节）：按来源、级别筛，能搜索（高亮匹配词）、能暂停滚动；点服务行就筛到那个服务。
use std::ops::Range;

use gpui_kit::component::button::{Button, ButtonVariants as _, Toggle, ToggleGroup, ToggleVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::message_scroller::MessageScroller;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::DashApp;
use crate::events::LogLevel;
use crate::ui::format;
use crate::ui::tokens::{Tokens, tnum};

const SOURCES: [&str; 7] = ["全部", "数据库", "后端", "rs-server", "前端", "任务", "面板"];
const LEVELS: [&str; 3] = ["全部级别", "警告及以上", "错误"];

/// Unicode 安全的忽略大小写子串匹配范围：严格升序、不重叠、落在原串 UTF-8 字符边界上。
pub(crate) fn highlight_ranges_ci(text: &str, query: &str) -> Vec<Range<usize>> {
    let needle = query.trim();
    if needle.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let q_lower: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
    if q_lower.is_empty() {
        return Vec::new();
    }
    if text.is_ascii() && needle.is_ascii() {
        let tb = text.as_bytes();
        let nb = needle.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i + nb.len() <= tb.len() {
            if tb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
                out.push(i..i + nb.len());
                i += nb.len();
            } else {
                i += 1;
            }
        }
        return out;
    }
    let chars: Vec<(usize, usize, char)> = text.char_indices().map(|(s, c)| (s, s + c.len_utf8(), c)).collect();
    let mut out = Vec::new();
    let mut ci = 0usize;
    while ci < chars.len() {
        let mut matched_end = None;
        let mut qi = 0usize;
        let mut k = ci;
        'probe: while k < chars.len() && qi < q_lower.len() {
            for lc in chars[k].2.to_lowercase() {
                if qi >= q_lower.len() || lc != q_lower[qi] {
                    break 'probe;
                }
                qi += 1;
            }
            k += 1;
            if qi == q_lower.len() {
                matched_end = Some((chars[k - 1].1, k));
                break;
            }
        }
        if let Some((end_byte, next_ci)) = matched_end {
            let start_byte = chars[ci].0;
            if end_byte > start_byte {
                out.push(start_byte..end_byte);
            }
            ci = next_ci;
        } else {
            ci += 1;
        }
    }
    out
}

impl DashApp {
    pub(crate) fn render_logs(&self, t: &Tokens, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let view = self.log_view.clone();
        let query = self.log_filter.search.clone();
        let hl_style = HighlightStyle {
            background_color: Some(t.warn_fill.opacity(0.32)),
            color: Some(t.ink),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let (muted, warn, bad, ink, mono) = (t.muted, t.warn_text, t.bad_text, t.ink, t.mono.clone());
        let scroller = MessageScroller::new("log-list", self.log_state.clone(), move |ix, _window, _cx| {
            let line = view.borrow().get(ix).cloned();
            let row = h_flex().w_full().gap_3().px_3().h(px(20.)).items_center().text_xs().font_family(mono.clone());
            match line {
                Some(l) => {
                    let (lvl, color) = match l.level {
                        LogLevel::Error => ("ERROR", bad),
                        LogLevel::Warn => ("WARN", warn),
                        LogLevel::Info => ("", muted),
                    };
                    let ranges = highlight_ranges_ci(&l.text, &query);
                    let text_el: AnyElement = if ranges.is_empty() {
                        div().child(l.text).into_any_element()
                    } else {
                        let hl = ranges.into_iter().map(|r| (r, hl_style));
                        StyledText::new(l.text).with_highlights(hl).into_any_element()
                    };
                    row.child(div().w(px(92.)).flex_shrink_0().text_color(muted).child(l.time))
                        .child(div().w(px(68.)).flex_shrink_0().whitespace_nowrap().truncate().text_color(muted).child(l.source.label()))
                        .child(div().w(px(40.)).flex_shrink_0().text_color(color).child(lvl))
                        .child(div().flex_1().min_w_0().whitespace_nowrap().truncate().text_color(ink).child(text_el))
                }
                None => row.child("…"),
            }
        })
        .with_row_style(StyleRefinement::default().pt(px(0.)).pb(px(0.)))
        .with_jump_button_label("回到最新")
        .size_full();

        let source = self.log_filter.source;
        let level_ix = match self.log_filter.min_level {
            None => 0,
            Some(LogLevel::Warn) | Some(LogLevel::Info) => 1,
            Some(LogLevel::Error) => 2,
        };
        let shown = self.log_view.borrow().len();
        let kept = self.logs.kept() + self.panel_logs.kept();

        let sources = ToggleGroup::new("log-source")
            .segmented()
            .single()
            .outline()
            .small()
            .children(SOURCES.iter().enumerate().map(|(k, label)| Toggle::new(("src", k)).label(*label).checked(source == k)))
            .on_click(cx.listener(|this, checks: &Vec<bool>, _, cx| {
                let src = checks.iter().position(|c| *c).unwrap_or(0);
                this.set_log_source(src, cx);
            }));
        let levels = ToggleGroup::new("log-level")
            .segmented()
            .single()
            .outline()
            .small()
            .children(LEVELS.iter().enumerate().map(|(k, label)| Toggle::new(("lvl", k)).label(if narrow && k == 1 { "警告+" } else { *label }).checked(level_ix == k)))
            .on_click(cx.listener(|this, checks: &Vec<bool>, _, cx| {
                let level = match checks.iter().position(|c| *c) {
                    Some(1) => Some(LogLevel::Warn),
                    Some(2) => Some(LogLevel::Error),
                    _ => None,
                };
                this.set_log_level(level, cx);
            }));

        // 底色用页面色：gpui-kit 分段按钮的选中填充正是 muted 那个灰，工具栏也用它的话选中段就看不出来
        let toolbar = h_flex()
            .h_10()
            .flex_shrink_0()
            .px_3()
            .gap_3()
            .items_center()
            .bg(t.page)
            .border_b_1()
            .border_color(t.line)
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("日志"))
            .child(sources)
            .child(levels)
            .child(
                div()
                    .id("level-hint")
                    .child(Icon::new(IconName::Info).size_3p5().text_color(t.muted))
                    .when(self.hover_ui(), |this| this.tooltip(|window, cx| Tooltip::new("级别按行内关键字判断（ERROR、WARN、错误、失败…）；各服务日志格式不同，只作参考").build(window, cx))),
            )
            .child(div().w(px(if narrow { 160. } else { 220. })).child(Input::new(&self.search).small().prefix(Icon::new(IconName::Search).size_3p5()).cleanable(true)))
            .child(
                Toggle::new("log-pause")
                    .outline()
                    .small()
                    .icon(IconName::Pause)
                    .label("暂停")
                    .checked(self.log_paused)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| this.set_log_paused(*checked, cx))),
            )
            .when(self.log_paused && self.log_pending > 0, |this| {
                this.child(div().text_xs().text_color(t.warn_text).font_features(tnum()).child(format!("新增 {} 行", format::thousands(self.log_pending))))
                    .child(Button::new("log-resume").ghost().xsmall().label("回到最新").on_click(cx.listener(|this, _, _, cx| this.set_log_paused(false, cx))))
            })
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(t.muted)
                    .font_features(tnum())
                    .whitespace_nowrap()
                    .child(format!("显示 {} / 共 {} 行", format::thousands(shown as u64), format::thousands(kept as u64))),
            );

        v_flex()
            .size_full()
            .border_1()
            .border_color(t.line)
            .rounded(t.radius_lg)
            .overflow_hidden()
            .child(toolbar)
            .child(div().flex_1().min_h_0().child(scroller))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::highlight_ranges_ci;

    #[test]
    fn highlights_ascii_and_unicode_safely_without_overlap() {
        assert!(highlight_ranges_ci("hello world", "").is_empty());
        assert_eq!(highlight_ranges_ci("Error: error in ERROR", "error"), vec![0..5, 7..12, 16..21]);
        assert_eq!(highlight_ranges_ci("aaa", "aa"), vec![0..2]);

        let zh = "连接失败：Agent 错误，再试失败";
        let ranges = highlight_ranges_ci(zh, "失败");
        assert_eq!(ranges.len(), 2);
        for w in ranges.windows(2) {
            assert!(w[0].end <= w[1].start);
        }
        for r in ranges {
            assert_eq!(&zh[r], "失败");
        }

        // Turkish İ lowercases to "i\u{307}" (different byte len from 'İ'): boundaries stay valid on original text
        let tr = "A\u{0130}B i\u{0307} C";
        let tr_ranges = highlight_ranges_ci(tr, "i\u{0307}");
        assert_eq!(tr_ranges.len(), 2);
        for r in tr_ranges {
            assert!(tr.is_char_boundary(r.start) && tr.is_char_boundary(r.end));
        }
    }
}
