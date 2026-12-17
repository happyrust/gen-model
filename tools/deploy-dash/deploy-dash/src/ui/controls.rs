//! 部署控制条（顶栏下面一行）：「增量同步」开关、「生成模型」勾选、两个前端（启用了 rs-server 时 plant-ui 指它，另带后端界面）的地址。
//! 增量同步以后端的 `queue_paused` 为准；生成模型缺省不勾，勾上才打开选库的抽屉。
//! 每个控件都有读得出来的名字（AccessKit），agent-desktop 能按名字点。
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::DashApp;
use crate::model::{JobKind, RS_FORWARD_MAJORS, RS_FORWARD_ROLES, ReasonCode, Svc, SvcState};
use crate::ui::tokens::{Tokens, tnum};

impl DashApp {
    pub(crate) fn render_controls(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let snap = self.st.snapshot.as_ref();
        let backend_up = self.st.backend_up();
        let incr = snap.and_then(|s| s.increments_on());
        let generating = self.st.job.as_ref().is_some_and(|j| j.kind == JobKind::Init);
        let svc_ok = |svc: Svc| snap.and_then(|s| s.svc(svc)).is_some_and(|x| x.state == SvcState::Ok);
        let urls = snap.map(|s| s.urls.clone()).unwrap_or_default();
        let (incr_text, incr_color) = match incr {
            Some(true) => ("开 · 文件变了就处理", t.ink2),
            Some(false) => ("关 · 批次先攒着不处理", t.muted),
            None => (self.st.backend_down_label(), t.muted),
        };
        let generated = self.dbnums.iter().filter(|r| r.initialized).count();
        let gen_text = if generating {
            let dbs = self.generating.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("、");
            format!("生成中：库 {dbs}")
        } else if self.gen_checked {
            format!("已勾 {} 个库", self.picked.len())
        } else if generated > 0 {
            format!("不勾不生成 · 已生成 {generated} 个库")
        } else {
            "缺省不生成".to_string()
        };
        let p3d = urls.frontend.clone();
        // plant-ui 网页版（与网页面板 plantUiLinks 同一口径）：启用了 rs-server 就指它根路径上那份（和它的接口同源），
        // 以它正常为开关、没起好时置灰并说原因，这时后端根路径另列「后端界面」；没启用 rs-server 还是后端自带的那份。
        let rs = snap.and_then(|s| s.svc(Svc::RsServer)).filter(|x| x.enabled && x.state != SvcState::Disabled && !urls.rs_server.is_empty());
        let via_rs = rs.is_some();
        let (pui_display, pui, pui_ok, pui_why) = match rs {
            Some(x) if x.state == SvcState::Ok => (urls.rs_server.clone(), self.rs_server_open_url(&urls.rs_server), true, String::new()),
            Some(x) => (urls.rs_server.clone(), urls.rs_server.clone(), false, rs_down_phrase(x.state, x.reason_code, x.pid)),
            None => (urls.backend.clone(), urls.backend.clone(), svc_ok(Svc::Backend), String::new()),
        };
        let backend_ui = urls.backend.clone();
        let selected_tester = self.selected_rs_forward_user().cloned();
        let has_tester = selected_tester.is_some();
        let tester_label = match &selected_tester {
            Some(u) => format!("测试人员：{}", u.display_label()),
            None if !self.rs_forward_user.is_empty() => format!("测试人员：{}（未加载）", self.rs_forward_user),
            None => "测试人员：不带人员".to_string(),
        };
        let major_label = RS_FORWARD_MAJORS
            .iter()
            .find(|(code, _)| *code == self.rs_forward_major)
            .map(|(_, name)| *name)
            .unwrap_or(&self.rs_forward_major);
        let role_label = RS_FORWARD_ROLES
            .iter()
            .find(|(code, _)| *code == self.rs_forward_role)
            .map(|(_, name)| *name)
            .unwrap_or(&self.rs_forward_role);
        let users_snapshot = self.rs_users.users.clone();
        let cur_user_code = self.rs_forward_user.clone();
        let cur_major = self.rs_forward_major.clone();
        let cur_role = self.rs_forward_role.clone();
        let tester_tip = if !self.rs_users.reason.is_empty() {
            format!("{}（{}）", tester_label, self.rs_users.display_reason())
        } else {
            "选择 rs-server /forward 跳转携带的测试人员".to_string()
        };
        let weak = cx.entity().downgrade();
        let link = |id: &'static str, title: &'static str, display_url: String, open_url: String, enabled: bool, why: &str| {
            let shown = if !enabled && !why.is_empty() {
                why.to_string()
            } else if display_url.is_empty() {
                "—".to_string()
            } else {
                display_url.trim_end_matches('/').to_string()
            };
            let tip = if why.is_empty() { format!("在浏览器里打开 {title}：{open_url}") } else { format!("{why}，起好后才能打开 {title}") };
            Button::new(id)
                .ghost()
                .small()
                .icon(IconName::ExternalLink)
                .label(format!("{title}  {shown}"))
                .accessibility_label(format!("打开 {title}"))
                .disabled(!enabled || open_url.is_empty())
                .when(self.hover_ui(), |b| b.tooltip(tip))
                .on_click(move |_, _, cx| cx.open_url(&open_url))
        };
        h_flex()
            .w_full()
            .h(px(44.))
            .flex_shrink_0()
            .px_4()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(t.line)
            .child(
                Switch::new("incr-switch")
                    .checked(incr == Some(true))
                    .label("增量同步")
                    .accessibility_label("开始增量同步")
                    .disabled(!backend_up || generating || incr.is_none())
                    .when(self.hover_ui(), |s| s.tooltip("开 = 后端处理文件变化（增量）；关 = 队列暂停，变化先攒着。以后端的 queue_paused 为准"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| this.set_increments(*checked, cx))),
            )
            .child(div().text_xs().text_color(incr_color).whitespace_nowrap().child(incr_text))
            .child(div().w(px(1.)).h(px(18.)).bg(t.line).mx_1())
            .child(
                Checkbox::new("gen-model")
                    .label("生成模型")
                    .accessibility_label("生成模型")
                    .checked(self.gen_checked)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| this.toggle_generate(*checked, window, cx))),
            )
            .child(div().text_xs().text_color(if generating { t.accent } else { t.muted }).font_features(tnum()).whitespace_nowrap().child(gen_text))
            .child(div().flex_1())
            .child(link("open-plant3d-web", "plant3d-web", p3d.clone(), p3d, svc_ok(Svc::Frontend), ""))
            .when(via_rs, |this| {
                let w_user = weak.clone();
                let w_major = weak.clone();
                let w_role = weak.clone();
                let users = users_snapshot.clone();
                let cur_u = cur_user_code.clone();
                let cur_m = cur_major.clone();
                let cur_r = cur_role.clone();
                this.child(
                    Button::new("rs-forward-user")
                        .outline()
                        .small()
                        .label(tester_label.clone())
                        .accessibility_label("选择 rs-server 测试人员")
                        .when(self.hover_ui(), |b| b.tooltip(tester_tip.clone()))
                        .dropdown_menu(move |mut menu, _, _| {
                            let w_none = w_user.clone();
                            let none_lbl = if cur_u.is_empty() { "✓ 不带人员" } else { "不带人员" };
                            menu = menu.item(PopupMenuItem::new(none_lbl).on_click(move |_, _, cx| {
                                let _ = w_none.update(cx, |app, cx| app.set_rs_forward_user(String::new(), cx));
                            }));
                            if !users.is_empty() {
                                menu = menu.separator();
                            }
                            for u in &users {
                                let code = u.code.clone();
                                let w = w_user.clone();
                                let mark = if cur_u == u.code { "✓ " } else { "" };
                                menu = menu.item(PopupMenuItem::new(format!("{mark}{}", u.display_label())).on_click(move |_, _, cx| {
                                    let c = code.clone();
                                    let _ = w.update(cx, |app, cx| app.set_rs_forward_user(c, cx));
                                }));
                            }
                            let w_ref = w_user.clone();
                            menu.separator().item(PopupMenuItem::new("刷新人员列表").icon(IconName::RefreshCw).on_click(move |_, _, cx| {
                                let _ = w_ref.update(cx, |app, cx| app.refresh_rs_forward_users(cx));
                            }))
                        }),
                )
                .child(
                    Button::new("rs-forward-major")
                        .outline()
                        .small()
                        .label(format!("专业：{major_label}"))
                        .accessibility_label("选择 rs-server 测试专业")
                        .disabled(!has_tester)
                        .when(self.hover_ui(), |b| b.tooltip("选择 /forward 携带的专业"))
                        .dropdown_menu(move |mut menu, _, _| {
                            for (code, name) in RS_FORWARD_MAJORS {
                                let c = (*code).to_string();
                                let w = w_major.clone();
                                let mark = if cur_m == *code { "✓ " } else { "" };
                                menu = menu.item(PopupMenuItem::new(format!("{mark}{name} ({code})")).on_click(move |_, _, cx| {
                                    let val = c.clone();
                                    let _ = w.update(cx, |app, cx| app.set_rs_forward_major(val, cx));
                                }));
                            }
                            menu
                        }),
                )
                .child(
                    Button::new("rs-forward-role")
                        .outline()
                        .small()
                        .label(format!("角色：{role_label}"))
                        .accessibility_label("选择 rs-server 测试角色")
                        .disabled(!has_tester)
                        .when(self.hover_ui(), |b| b.tooltip("选择 /forward 携带的角色"))
                        .dropdown_menu(move |mut menu, _, _| {
                            for (code, name) in RS_FORWARD_ROLES {
                                let c = (*code).to_string();
                                let w = w_role.clone();
                                let mark = if cur_r == *code { "✓ " } else { "" };
                                menu = menu.item(PopupMenuItem::new(format!("{mark}{name}")).on_click(move |_, _, cx| {
                                    let val = c.clone();
                                    let _ = w.update(cx, |app, cx| app.set_rs_forward_role(val, cx));
                                }));
                            }
                            menu
                        }),
                )
            })
            .child(link("open-plant-ui", "plant-ui", pui_display, pui, pui_ok, &pui_why))
            .when(via_rs, |this| this.child(link("open-backend-ui", "后端界面", backend_ui.clone(), backend_ui, svc_ok(Svc::Backend), "")))
            .when(!self.driver.is_real(), |this| {
                this.child(h_flex().gap_1().items_center().text_xs().text_color(t.muted).child(Icon::new(IconName::Info).size_3p5()).child("模拟数据"))
            })
            .into_any_element()
    }
}

/// rs-server 启用了但没起好时，「plant-ui」置灰要说的原因（和网页面板同一说法）。
fn rs_down_phrase(state: SvcState, reason: ReasonCode, pid: u32) -> String {
    match state {
        SvcState::Stopped => "rs-server 没在跑".to_string(),
        SvcState::Bad => {
            let why = match reason {
                ReasonCode::None if pid == 0 => "进程不在",
                ReasonCode::None => "检查没通过",
                r => r.phrase(),
            };
            format!("rs-server 异常（{why}）")
        }
        _ if reason == ReasonCode::WaitingStorageVersion => "rs-server 在等库版本一致".to_string(),
        _ => "rs-server 还没起好".to_string(),
    }
}

#[cfg(test)]
mod tests {
    // 不用 super::*：上面 glob 进来的 gpui 带一个同名的 test 宏，#[test] 会递归展开。
    use super::rs_down_phrase;
    use crate::model::{ReasonCode, SvcState};

    #[test]
    fn rs_down_phrase_says_why_plant_ui_is_off() {
        assert_eq!(rs_down_phrase(SvcState::Stopped, ReasonCode::None, 0), "rs-server 没在跑");
        assert_eq!(rs_down_phrase(SvcState::Bad, ReasonCode::None, 0), "rs-server 异常（进程不在）");
        assert_eq!(rs_down_phrase(SvcState::Bad, ReasonCode::None, 42), "rs-server 异常（检查没通过）");
        assert_eq!(rs_down_phrase(SvcState::Bad, ReasonCode::PortTaken, 0), "rs-server 异常（端口被占）");
        assert_eq!(rs_down_phrase(SvcState::Waiting, ReasonCode::WaitingStorageVersion, 0), "rs-server 在等库版本一致");
        assert_eq!(rs_down_phrase(SvcState::Waiting, ReasonCode::None, 0), "rs-server 还没起好");
    }
}
