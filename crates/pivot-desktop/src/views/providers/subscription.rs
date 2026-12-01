use crate::components::button::NativeButton;
use crate::components::icons::{lucide_icon, lucide_spinner};
use crate::components::switch::NativeSwitch;
use crate::i18n::Locale;
use crate::theme::ThemePalette;
use crate::views::providers::context_menu::format_short_reset_time;
use crate::views::providers::editor::{EditorTab, ModelAccountFilter, ProviderEditorState};
use crate::PivotApp;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pivot_core::db::SubscriptionAccount;
use pivot_core::model_catalog::collapse_provider_models;
use pivot_core::oauth::{account_supports_model, AccountQuota, QuotaBucket, ResetCredit};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelAccountCoverage {
    pub supported_enabled: usize,
    pub total_enabled: usize,
    pub exclusive_plan: Option<String>,
    pub supported_labels: Vec<String>,
}

/// 获取账号已确认的订阅等级（优先账号自身持久化值，其次配额响应；空串视为 None，绝不设默认值）
pub fn resolve_account_plan<'a>(
    acc: &'a SubscriptionAccount,
    quota: Option<&'a AccountQuota>,
) -> Option<&'a str> {
    acc.plan_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            quota
                .and_then(|q| q.plan_type.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

/// 统一渲染三档分层视觉等级徽章（仅在等级明确已知时调用）
pub fn render_plan_badge(plan: &str, palette: ThemePalette) -> Div {
    let lower = plan.trim().to_ascii_lowercase();
    let is_high_tier = lower.contains("ultra")
        || lower.contains("super")
        || lower.contains("heavy")
        || (lower.contains("pro") && !lower.contains("lite"))
        || lower.contains("team")
        || lower.contains("enterprise");
    let is_free = lower == "free" || lower.contains("free");

    let (bg, border, fg) = if is_high_tier {
        (
            palette.blue_soft_bg,
            palette.blue_soft_border,
            palette.blue_text,
        )
    } else if is_free {
        (
            palette.muted_subtle,
            palette.border_subtle,
            palette.muted_foreground,
        )
    } else {
        (palette.secondary, palette.border_subtle, palette.foreground)
    };

    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .flex_shrink_0()
        .child(plan.trim().to_string())
}

/// 统计账号在当前候选模型池中支持的逻辑模型数量（未探测支持列表返回 None）
pub fn account_supported_logical_count(
    acc: &SubscriptionAccount,
    pool_models: &[String],
) -> Option<usize> {
    acc.supported_models.as_ref()?;
    let logical = collapse_provider_models(pool_models);
    Some(
        logical
            .iter()
            .filter(|entry| entry.raw_ids.iter().any(|id| account_supports_model(acc, id)))
            .count(),
    )
}

/// 计算单模型或逻辑模型组在已启用账号池中的支持覆盖情况
pub fn compute_model_coverage(
    accounts: &[SubscriptionAccount],
    quotas: &HashMap<String, AccountQuota>,
    raw_ids: &[String],
) -> ModelAccountCoverage {
    let enabled_accounts: Vec<&SubscriptionAccount> =
        accounts.iter().filter(|a| a.enabled).collect();
    let total_enabled = enabled_accounts.len();

    let mut supporting: Vec<&SubscriptionAccount> = Vec::new();
    for acc in &enabled_accounts {
        if raw_ids.iter().any(|id| account_supports_model(acc, id)) {
            supporting.push(*acc);
        }
    }

    let supported_enabled = supporting.len();
    let exclusive_plan = if supported_enabled > 0 && supported_enabled < total_enabled {
        let plans: Vec<Option<&str>> = supporting
            .iter()
            .map(|acc| resolve_account_plan(acc, quotas.get(&acc.id)))
            .collect();
        if plans.iter().all(|p| p.is_some()) {
            let mut distinct = HashSet::new();
            for p in plans.iter().flatten() {
                distinct.insert(p.to_ascii_lowercase());
            }
            if distinct.len() == 1 {
                plans.into_iter().flatten().next().map(str::to_string)
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let supported_labels = supporting
        .into_iter()
        .map(|acc| {
            let email = acc
                .email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let short: String = acc.id.chars().take(8).collect();
                    format!("Account {}", short)
                });
            if let Some(plan) = resolve_account_plan(acc, quotas.get(&acc.id)) {
                format!("{} ({})", email, plan)
            } else {
                email
            }
        })
        .collect();

    ModelAccountCoverage {
        supported_enabled,
        total_enabled,
        exclusive_plan,
        supported_labels,
    }
}

/// 判断已启用订阅账号池是否存在订阅等级或模型权限差异（单账号或完全同级返回 false）
pub fn pool_has_heterogeneous_tiers(
    accounts: &[SubscriptionAccount],
    quotas: &HashMap<String, AccountQuota>,
    pool_models: &[String],
) -> bool {
    let enabled_accounts: Vec<&SubscriptionAccount> =
        accounts.iter().filter(|a| a.enabled).collect();
    if enabled_accounts.len() <= 1 {
        return false;
    }

    let mut known_plans = HashSet::new();
    for acc in &enabled_accounts {
        if let Some(plan) = resolve_account_plan(acc, quotas.get(&acc.id)) {
            known_plans.insert(plan.to_ascii_lowercase());
        }
    }
    if known_plans.len() > 1 {
        return true;
    }

    if enabled_accounts.iter().any(|a| a.supported_models.is_some()) {
        let logical = collapse_provider_models(pool_models);
        for entry in logical {
            let cov = compute_model_coverage(accounts, quotas, &entry.raw_ids);
            if cov.supported_enabled > 0 && cov.supported_enabled < cov.total_enabled {
                return true;
            }
        }
    }

    false
}

/// 统计已勾选模型中因高阶账号停用/缺失而失去可用账号支持的逻辑模型数
pub fn count_unsupported_selected_models(
    accounts: &[SubscriptionAccount],
    selected_models: &[String],
) -> usize {
    if accounts.is_empty() || selected_models.is_empty() {
        return 0;
    }
    let is_no_acc = |id: &str| -> bool {
        let known = accounts.iter().any(|acc| {
            acc.supported_models.is_some() && account_supports_model(acc, id)
        });
        known
            && !accounts
                .iter()
                .any(|acc| acc.enabled && account_supports_model(acc, id))
    };

    collapse_provider_models(selected_models)
        .iter()
        .filter(|entry| entry.raw_ids.iter().any(|id| is_no_acc(id)))
        .count()
}

fn is_chatgpt_editor(editor: &ProviderEditorState) -> bool {
    editor.preset_id.as_deref() == Some("chatgpt_subscription") || editor.protocol == "chatgpt"
}

fn is_grok_editor(editor: &ProviderEditorState) -> bool {
    editor.preset_id.as_deref() == Some("grok_subscription") || editor.protocol == "grok"
}

fn clean_quota_label(label: &str) -> String {
    if label.contains("Claude") && (label.contains("5小时") || label.contains("5h")) {
        return "Claude (5h)".to_string();
    }
    if label.contains("Claude") && (label.contains("周") || label.contains("week")) {
        return "Claude (周)".to_string();
    }
    if label.contains("Gemini") && (label.contains("5小时") || label.contains("5h")) {
        return "Gemini (5h)".to_string();
    }
    if label.contains("Gemini") && (label.contains("周") || label.contains("week")) {
        return "Gemini (周)".to_string();
    }
    label
        .replace("周期配额", "")
        .replace("配额", "")
        .trim()
        .to_string()
}

fn is_account_auth_expired(acc: &SubscriptionAccount, quota: Option<&AccountQuota>, now_ts: i64) -> bool {
    if acc.auth_invalid {
        return true;
    }
    if acc.refresh_token.as_deref().unwrap_or("").is_empty()
        && acc.expires_at > 0
        && acc.expires_at <= now_ts
    {
        return true;
    }
    if let Some(err) = quota.and_then(|q| q.error.as_deref()) {
        if pivot_core::oauth::is_token_revoked_or_invalid(err)
            || err.contains("失效")
            || err.contains("重新登录")
            || err.contains("重新授权")
        {
            return true;
        }
    }
    false
}

pub fn render_subscription_section(
    app: &PivotApp,
    editor: &ProviderEditorState,
    palette: ThemePalette,
    _window: &mut Window,
    cx: &mut Context<PivotApp>,
) -> Div {
    let locale = app.prefs.locale;
    let is_chatgpt = is_chatgpt_editor(editor);
    let is_grok = is_grok_editor(editor);
    let account_type = if is_chatgpt {
        "chatgpt"
    } else if is_grok {
        "grok"
    } else {
        "antigravity"
    };
    let now_ts = chrono::Utc::now().timestamp();

    let total_count = editor.sub_accounts.len();
    let has_heterogeneous = pool_has_heterogeneous_tiers(
        &editor.sub_accounts,
        &editor.sub_quotas,
        &editor.model_pool,
    );
    let active_count = editor
        .sub_accounts
        .iter()
        .filter(|a| {
            a.enabled
                && a.cooldown_until <= now_ts
                && !is_account_auth_expired(a, editor.sub_quotas.get(&a.id), now_ts)
        })
        .count();

    div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        // 1. 授权账号池标题栏 + 操作按钮
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.foreground)
                                .child(locale.pick("账号", "Accounts")),
                        )
                        .child(if total_count > 0 {
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(if active_count > 0 {
                                    palette.emerald_soft_bg
                                } else {
                                    palette.rose_soft_bg
                                })
                                .border_1()
                                .border_color(if active_count > 0 {
                                    palette.emerald_soft_border
                                } else {
                                    palette.rose_soft_border
                                })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if active_count > 0 {
                                    palette.emerald_text
                                } else {
                                    palette.rose_text
                                })
                                .child(format!(
                                    "{} / {} {}",
                                    active_count,
                                    total_count,
                                    locale.pick("可用", "active")
                                ))
                        } else {
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(palette.muted)
                                .text_size(px(10.5))
                                .text_color(palette.muted_foreground)
                                .child(locale.pick("未连接", "Not linked"))
                        })
                        .when(total_count > 1, |el| {
                            el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(palette.muted_foreground)
                                    .child(if has_heterogeneous {
                                        locale.pick("· 按模型能力路由", "· Routed by model tier")
                                    } else {
                                        locale.pick("· 自动轮询均衡", "· Round-robin")
                                    }),
                            )
                        }),
                )
                .when(total_count > 0, |el| {
                    let acct_kind = account_type.to_string();
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(is_chatgpt || is_grok, |row| {
                                row.child(
                                    NativeButton::new(
                                        locale.pick("导入本地凭据", "Import Local"),
                                        palette,
                                    )
                                    .outline()
                                    .xs()
                                    .disabled(editor.importing_codex || editor.connecting_oauth)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if is_grok {
                                            this.editor_import_grok_account(cx);
                                        } else {
                                            this.editor_import_codex_account(cx);
                                        }
                                    })),
                                )
                            })
                            .child(
                                NativeButton::new(
                                    locale.pick("添加账号", "Add Account"),
                                    palette,
                                )
                                .outline()
                                .xs()
                                .icon(IconName::Plus)
                                .disabled(editor.connecting_oauth || editor.importing_codex)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.editor_start_subscription_oauth(acct_kind.clone(), cx);
                                })),
                            ),
                    )
                }),
        )
        // OAuth 等待提示条
        .when(editor.connecting_oauth, |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(6.0))
                    .bg(palette.blue_soft_bg)
                    .border_1()
                    .border_color(palette.blue_soft_border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(lucide_spinner(
                                "oauth_waiting_spinner",
                                13.0,
                                palette.blue_text,
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.blue_text)
                                    .child(locale.pick(
                                        "已在浏览器打开登录页，请完成授权…",
                                        "Browser opened. Complete sign-in to continue…",
                                    )),
                            ),
                    ),
            )
        })
        // 3. 空账号引导卡片 或 已连接账号卡片列表
        .child(if total_count == 0 {
            render_empty_accounts_card(
                editor,
                is_chatgpt,
                is_grok,
                account_type,
                locale,
                palette,
                cx,
            )
        } else {
            let mut list = div()
                .w_full()
                .rounded(px(8.0))
                .bg(palette.card)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .flex()
                .flex_col();

            for (idx, acc) in editor.sub_accounts.iter().enumerate() {
                list = list.child(render_account_row(
                    acc,
                    idx > 0,
                    has_heterogeneous,
                    account_type,
                    now_ts,
                    editor,
                    locale,
                    palette,
                    cx,
                ));
            }
            list
        })
}

fn render_empty_accounts_card(
    editor: &ProviderEditorState,
    is_chatgpt: bool,
    is_grok: bool,
    account_type: &str,
    locale: Locale,
    palette: ThemePalette,
    cx: &mut Context<PivotApp>,
) -> Div {
    let acct_kind = account_type.to_string();
    let busy = editor.connecting_oauth || editor.importing_codex;

    div()
        .w_full()
        .rounded(px(8.0))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .px(px(16.0))
        .py(px(18.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .child(
            div()
                .size(px(30.0))
                .rounded_full()
                .bg(palette.icon_slot_bg)
                .border_1()
                .border_color(palette.icon_slot_border)
                .flex()
                .items_center()
                .justify_center()
                .child(lucide_icon(IconName::Zap, 14.0, palette.muted_foreground)),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.muted_foreground)
                .text_center()
                .child(if is_chatgpt {
                    locale.pick(
                        "连接 ChatGPT Plus / Pro / Team 账号，或直接导入本地 Codex CLI 登录凭据",
                        "Connect your ChatGPT subscription or import local Codex CLI credentials",
                    )
                } else if is_grok {
                    locale.pick(
                        "连接 Grok / X 订阅账号，或直接导入本地 Grok CLI 登录凭据",
                        "Connect your Grok subscription or import local Grok CLI credentials",
                    )
                } else {
                    locale.pick(
                        "授权 Google 账号以接入 Antigravity 官方订阅模型池",
                        "Sign in with Google to access Antigravity subscription models",
                    )
                }),
        )
        .child(if is_chatgpt || is_grok {
            div()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .flex_wrap()
                .child(
                    NativeButton::new(
                        if is_grok {
                            locale.pick("从本地 Grok 导入", "Import from Grok")
                        } else {
                            locale.pick("从本地 Codex 导入", "Import from Codex")
                        },
                        palette,
                    )
                    .outline()
                    .sm()
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_grok {
                            this.editor_import_grok_account(cx);
                        } else {
                            this.editor_import_codex_account(cx);
                        }
                    })),
                )
                .child(
                    NativeButton::new(
                        locale.pick("网页授权登录", "Browser Sign In"),
                        palette,
                    )
                    .primary()
                    .sm()
                    .icon(IconName::ExternalLink)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.editor_start_subscription_oauth(acct_kind.clone(), cx);
                    })),
                )
        } else {
            div().child(
                NativeButton::new(
                    locale.pick("立即连接账号", "Connect Account"),
                    palette,
                )
                .primary()
                .sm()
                .icon(IconName::ExternalLink)
                .disabled(busy)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.editor_start_subscription_oauth(acct_kind.clone(), cx);
                })),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn render_account_row(
    acc: &SubscriptionAccount,
    has_top_border: bool,
    has_heterogeneous: bool,
    account_type: &str,
    now_ts: i64,
    editor: &ProviderEditorState,
    locale: Locale,
    palette: ThemePalette,
    cx: &mut Context<PivotApp>,
) -> Div {
    let acc_id = acc.id.clone();
    let quota = editor.sub_quotas.get(&acc_id);
    let is_loading_quota = editor.loading_quotas.get(&acc_id).copied().unwrap_or(false);
    let is_expanded = editor.expanded_quota_account_id.as_deref() == Some(acc_id.as_str());

    let auth_expired = is_account_auth_expired(acc, quota, now_ts);
    let cooldown_remaining = (acc.cooldown_until - now_ts).max(0);
    let family_cd = if cooldown_remaining == 0 {
        pivot_core::oauth::get_account_active_family_cooldown(&acc.id, now_ts)
    } else {
        None
    };
    let in_cooldown = acc.enabled && !auth_expired && (cooldown_remaining > 0 || family_cd.is_some());

    let dot_color = if !acc.enabled {
        palette.subtext
    } else if auth_expired {
        palette.rose_text
    } else if in_cooldown {
        palette.amber_text
    } else {
        palette.emerald_text
    };

    let email_label = acc
        .email
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let short = acc.id.chars().take(8).collect::<String>();
            format!("Account {}", short)
        });

    let plan_badge = resolve_account_plan(acc, quota);
    let supported_model_count = if has_heterogeneous {
        account_supported_logical_count(acc, &editor.model_pool)
    } else {
        None
    };

    let toggle_acc_id = acc_id.clone();
    let filter_acc_id = acc_id.clone();
    let next_enabled = !acc.enabled;
    let expand_acc_id = acc_id.clone();
    let delete_acc_id = acc_id.clone();
    let reauth_kind = account_type.to_string();

    div()
        .flex()
        .flex_col()
        .when(has_top_border, |el| {
            el.border_t_1().border_color(palette.border_subtle)
        })
        // 主行
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(12.0))
                .py(px(9.0))
                .when(!acc.enabled, |el| el.opacity(0.6))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .size(px(7.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.foreground)
                                .truncate()
                                .child(email_label),
                        )
                        .when_some(plan_badge, |el, plan| {
                            el.child(render_plan_badge(plan, palette))
                        })
                        .when_some(supported_model_count, |el, cnt| {
                            let target_acc_id = filter_acc_id.clone();
                            el.child(
                                div()
                                    .id(SharedString::from(format!("acc_model_cnt_{}", acc_id)))
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .cursor_pointer()
                                    .text_size(px(10.0))
                                    .text_color(palette.muted_foreground)
                                    .hover(move |s| {
                                        s.bg(palette.secondary).text_color(palette.foreground)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            if let Some(ed) = this.editor.as_mut() {
                                                ed.model_account_filter =
                                                    ModelAccountFilter::Account(
                                                        target_acc_id.clone(),
                                                    );
                                                ed.account_filter_picker_open = false;
                                                ed.active_tab = EditorTab::Models;
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .child(format!(
                                        "{} {}",
                                        cnt,
                                        locale.pick("模型", "models")
                                    )),
                            )
                        })
                        .when(auth_expired, |el| {
                            el.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(palette.rose_soft_bg)
                                    .border_1()
                                    .border_color(palette.rose_soft_border)
                                    .text_size(px(10.0))
                                    .text_color(palette.rose_text)
                                    .flex_shrink_0()
                                    .child(locale.pick("授权失效", "Expired")),
                            )
                        })
                        .when(in_cooldown, |el| {
                            let badge_text = if cooldown_remaining > 0 {
                                format!("{} {}s", locale.pick("冷却", "Cooldown"), cooldown_remaining)
                            } else if let Some((fam_name, fam_rem)) = family_cd {
                                if fam_rem >= 60 {
                                    format!(
                                        "{} {} {}m",
                                        fam_name,
                                        locale.pick("冷却", "CD"),
                                        (fam_rem + 59) / 60
                                    )
                                } else {
                                    format!(
                                        "{} {} {}s",
                                        fam_name,
                                        locale.pick("冷却", "CD"),
                                        fam_rem
                                    )
                                }
                            } else {
                                locale.pick("冷却", "Cooldown").to_string()
                            };
                            el.child(
                                div()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(palette.amber_soft_bg)
                                    .border_1()
                                    .border_color(palette.amber_soft_border)
                                    .text_size(px(10.0))
                                    .text_color(palette.amber_text)
                                    .flex_shrink_0()
                                    .child(badge_text),
                            )
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(if auth_expired {
                            NativeButton::new(locale.pick("重新授权", "Re-auth"), palette)
                                .outline()
                                .xs()
                                .disabled(editor.connecting_oauth)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.editor_start_subscription_oauth(reauth_kind.clone(), cx);
                                }))
                                .into_any_element()
                        } else {
                            NativeButton::new(
                                if is_expanded {
                                    locale.pick("收起配额", "Hide Quota")
                                } else {
                                    locale.pick("查看配额", "Quota")
                                },
                                palette,
                            )
                            .ghost()
                            .xs()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.editor_toggle_account_quota(expand_acc_id.clone(), cx);
                            }))
                            .into_any_element()
                        })
                        .child(
                            NativeSwitch::new(
                                format!("sub_acc_switch_{}", acc_id),
                                acc.enabled,
                                palette,
                            )
                            .xs()
                            .on_toggle(cx.listener(move |this, _, _, cx| {
                                this.editor_toggle_subscription_account(
                                    toggle_acc_id.clone(),
                                    next_enabled,
                                    cx,
                                );
                            })),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("del_sub_acc_{}", acc_id)))
                                .size(px(22.0))
                                .rounded(px(4.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(palette.muted_foreground)
                                .hover(move |s| {
                                    s.bg(palette.destructive_soft_bg)
                                        .text_color(palette.destructive_text)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.editor_delete_subscription_account(
                                            delete_acc_id.clone(),
                                            cx,
                                        );
                                    }),
                                )
                                .child(lucide_icon(
                                    IconName::X,
                                    12.5,
                                    palette.muted_foreground,
                                )),
                        ),
                ),
        )
        // 展开配额与重置卡详情面板
        .when(is_expanded, |el| {
            el.child(render_expanded_quota_panel(
                &acc_id,
                quota,
                is_loading_quota,
                editor.consuming_credit_id.as_deref(),
                locale,
                palette,
                cx,
            ))
        })
}

fn render_expanded_quota_panel(
    account_id: &str,
    quota: Option<&AccountQuota>,
    is_loading: bool,
    consuming_credit_id: Option<&str>,
    locale: Locale,
    palette: ThemePalette,
    cx: &mut Context<PivotApp>,
) -> Div {
    let refresh_acc_id = account_id.to_string();

    let mut panel = div()
        .px(px(12.0))
        .py(px(10.0))
        .bg(palette.muted_subtle)
        .border_t_1()
        .border_color(palette.border_subtle)
        .flex()
        .flex_col()
        .gap(px(8.0))
        // 面板小标题 + 刷新
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.muted_foreground)
                        .child(locale.pick("实时配额余量", "Live Quota")),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("refresh_sub_quota_{}", account_id)))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(palette.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.editor_refresh_account_quota(refresh_acc_id.clone(), cx);
                            }),
                        )
                        .child(if is_loading {
                            lucide_spinner(
                                format!("quota_spin_{}", account_id),
                                11.0,
                                palette.muted_foreground,
                            )
                            .into_any_element()
                        } else {
                            lucide_icon(IconName::RefreshCw, 11.0, palette.muted_foreground)
                                .into_any_element()
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(palette.muted_foreground)
                                .child(locale.pick("刷新", "Refresh")),
                        ),
                ),
        );

    if is_loading && quota.is_none() {
        return panel.child(
            div()
                .py(px(8.0))
                .text_size(px(11.0))
                .text_color(palette.muted_foreground)
                .child(locale.pick("正在查询上游实时配额…", "Fetching live quota…")),
        );
    }

    if let Some(q) = quota {
        if let Some(err) = q.error.as_deref().filter(|s| !s.is_empty()) {
            panel = panel.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(5.0))
                    .bg(palette.rose_soft_bg)
                    .border_1()
                    .border_color(palette.rose_soft_border)
                    .text_size(px(11.0))
                    .text_color(palette.rose_text)
                    .child(err.to_string()),
            );
        } else if q.buckets.is_empty() {
            panel = panel.child(
                div()
                    .py(px(4.0))
                    .text_size(px(11.0))
                    .text_color(palette.muted_foreground)
                    .child(locale.pick("当前暂无细分额度限制", "No quota limits reported")),
            );
        } else {
            // 双列配额进度条网格
            let mut grid = div().flex().flex_col().gap(px(6.0));
            for pair in q.buckets.chunks(2) {
                let mut row = div().flex().items_stretch().gap(px(6.0));
                for bucket in pair {
                    row = row.child(render_quota_bucket_cell(bucket, locale, palette));
                }
                if pair.len() == 1 {
                    row = row.child(div().flex_1());
                }
                grid = grid.child(row);
            }
            panel = panel.child(grid);
        }

        // ChatGPT 限流重置卡支持
        if let Some(credits) = q.reset_credits.as_ref().filter(|c| !c.is_empty()) {
            panel = panel.child(render_reset_credits_box(
                account_id,
                credits,
                consuming_credit_id,
                locale,
                palette,
                cx,
            ));
        }
    }

    panel
}

fn render_quota_bucket_cell(bucket: &QuotaBucket, locale: Locale, palette: ThemePalette) -> Div {
    let pct = (bucket.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as i32;
    let bar_color = if bucket.is_exhausted || pct <= 15 {
        palette.rose_text
    } else if pct <= 40 {
        palette.amber_text
    } else {
        palette.emerald_text
    };
    let reset_hint = format_short_reset_time(bucket.reset_time.as_deref(), locale);

    div()
        .flex_1()
        .min_w_0()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.foreground)
                        .truncate()
                        .child(clean_quota_label(&bucket.label)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .flex_shrink_0()
                        .when_some(reset_hint, |el, hint| {
                            el.child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(palette.subtext)
                                    .child(format!("↻{}", hint)),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(bar_color)
                                .child(format!("{}%", pct)),
                        ),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(4.0))
                .rounded_full()
                .bg(palette.muted)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(bar_color)
                        .w(relative((pct as f32 / 100.0).clamp(0.0, 1.0))),
                ),
        )
}

fn render_reset_credits_box(
    account_id: &str,
    credits: &[ResetCredit],
    consuming_credit_id: Option<&str>,
    locale: Locale,
    palette: ThemePalette,
    cx: &mut Context<PivotApp>,
) -> Div {
    let available: Vec<&ResetCredit> = credits
        .iter()
        .filter(|c| {
            let st = c.status.to_lowercase();
            st == "available" || st == "active" || st == "unused" || st.is_empty()
        })
        .collect();

    if available.is_empty() {
        return div();
    }

    let first_credit = available[0];
    let credit_id = first_credit.id.clone();
    let acc_id = account_id.to_string();
    let is_consuming = consuming_credit_id == Some(credit_id.as_str());
    let exp_short = format_short_reset_time(Some(first_credit.expires_at.as_str()), locale);

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .min_w_0()
                .child(lucide_icon(IconName::Sparkles, 12.0, palette.amber_text))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(palette.foreground)
                        .truncate()
                        .child(format!(
                            "{} × {}",
                            locale.pick("限流重置卡", "Reset Credits"),
                            available.len()
                        )),
                )
                .when_some(exp_short, |el, exp| {
                    el.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(palette.muted_foreground)
                            .child(format!(
                                "({} {})",
                                exp,
                                locale.pick("后过期", "left")
                            )),
                    )
                }),
        )
        .child(
            NativeButton::new(
                if is_consuming {
                    locale.pick("重置中…", "Applying…")
                } else {
                    locale.pick("使用重置卡", "Use Credit")
                },
                palette,
            )
            .outline()
            .xs()
            .disabled(consuming_credit_id.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.editor_consume_reset_credit(acc_id.clone(), credit_id.clone(), cx);
            })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_acc(
        id: &str,
        email: &str,
        enabled: bool,
        plan_type: Option<&str>,
        models: Option<Vec<&str>>,
    ) -> SubscriptionAccount {
        SubscriptionAccount {
            id: id.to_string(),
            provider_id: "prov".to_string(),
            account_type: "chatgpt".to_string(),
            email: Some(email.to_string()),
            access_token: "tok".to_string(),
            refresh_token: None,
            expires_at: 9_999_999_999,
            cooldown_until: 0,
            enabled,
            plan_type: plan_type.map(str::to_string),
            supported_models: models.map(|v| v.into_iter().map(str::to_string).collect()),
            auth_invalid: false,
            created_at: "now".to_string(),
            updated_at: "now".to_string(),
        }
    }

    #[::core::prelude::v1::test]
    fn heterogeneous_tier_and_coverage_detection() {
        let pool = vec![
            "gpt-5".to_string(),
            "gpt-6-pro-only".to_string(),
            "gpt-extra".to_string(),
        ];
        let quotas = HashMap::new();

        // 同等级、相同模型子集 -> 非异构
        let same = vec![
            sample_acc("a1", "a1@ex.com", true, Some("Plus"), Some(vec!["gpt-5"])),
            sample_acc("a2", "a2@ex.com", true, Some("Plus"), Some(vec!["gpt-5"])),
        ];
        assert!(!pool_has_heterogeneous_tiers(&same, &quotas, &pool));

        // 混池：Plus + Pro
        let mixed = vec![
            sample_acc("a1", "plus@ex.com", true, Some("Plus"), Some(vec!["gpt-5"])),
            sample_acc(
                "a2",
                "pro@ex.com",
                true,
                Some("Pro"),
                Some(vec!["gpt-5", "gpt-6-pro-only"]),
            ),
        ];
        assert!(pool_has_heterogeneous_tiers(&mixed, &quotas, &pool));

        let cov_common = compute_model_coverage(&mixed, &quotas, &["gpt-5".to_string()]);
        assert_eq!(cov_common.supported_enabled, 2);
        assert_eq!(cov_common.total_enabled, 2);
        assert_eq!(cov_common.exclusive_plan, None);

        let cov_pro = compute_model_coverage(&mixed, &quotas, &["gpt-6-pro-only".to_string()]);
        assert_eq!(cov_pro.supported_enabled, 1);
        assert_eq!(cov_pro.total_enabled, 2);
        assert_eq!(cov_pro.exclusive_plan.as_deref(), Some("Pro"));
        assert_eq!(cov_pro.supported_labels, vec!["pro@ex.com (Pro)"]);

        // 若独占账号没有确认等级（plan_type = None），exclusive_plan 必须回落 None，只按比例显示
        let unknown_tier = vec![
            sample_acc("a1", "one@ex.com", true, None, Some(vec!["gpt-5"])),
            sample_acc("a2", "two@ex.com", true, None, Some(vec!["gpt-5", "gpt-6-pro-only"])),
        ];
        assert!(pool_has_heterogeneous_tiers(&unknown_tier, &quotas, &pool));
        let cov_unknown =
            compute_model_coverage(&unknown_tier, &quotas, &["gpt-6-pro-only".to_string()]);
        assert_eq!(cov_unknown.exclusive_plan, None);
        assert_eq!(cov_unknown.supported_enabled, 1);
        assert_eq!(cov_unknown.supported_labels, vec!["two@ex.com"]);
    }

    #[::core::prelude::v1::test]
    fn counts_unsupported_selected_models_when_high_tier_disabled() {
        let accounts = vec![
            sample_acc("a1", "plus@ex.com", true, Some("Plus"), Some(vec!["gpt-5"])),
            sample_acc(
                "a2",
                "pro@ex.com",
                false,
                Some("Pro"),
                Some(vec!["gpt-5", "gpt-6-pro-only"]),
            ),
        ];
        let selected = vec!["gpt-5".to_string(), "gpt-6-pro-only".to_string()];
        assert_eq!(count_unsupported_selected_models(&accounts, &selected), 1);
    }
}
