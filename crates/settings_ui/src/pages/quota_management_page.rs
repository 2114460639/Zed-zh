use std::sync::Arc;

use agent::{UsageLedger, best_cached_report};
use agent_settings::AgentSettings;
use fs::Fs;
use gpui::{
    AnyElement, App, Context, ReadGlobal as _, ScrollHandle, SharedString, Window, prelude::*,
};
use language_model::{IconOrSvg, LanguageModelProvider, LanguageModelRegistry};
use settings::{Settings as _, SettingsStore};
use ui::{Button, ButtonStyle, Color, Divider, DividerColor, Icon, Label, LabelSize, prelude::*};
use zed_i18n::t;

use crate::{SettingsWindow, components::SettingsInputField};

/// Resolves the query URL and token for `provider_id`, preferring the
/// per-provider entry and falling back to the global `usage_quota_url` /
/// `usage_quota_token` settings.
fn effective_quota(provider_id: &str, cx: &App) -> (String, String) {
    let settings = AgentSettings::get_global(cx);
    let own = settings.provider_quotas.get(provider_id);
    let url = own
        .map(|quota| quota.url.clone())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| settings.usage_quota_url.clone());
    let token = own
        .map(|quota| quota.token.clone())
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| settings.usage_quota_token.clone());
    (url, token)
}

fn save_provider_quota_url(provider_id: &str, url: String, cx: &mut App) {
    let provider_id = provider_id.to_string();
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        let quotas = settings
            .agent
            .get_or_insert_default()
            .provider_quotas
            .get_or_insert_default();
        let key = Arc::<str>::from(provider_id.as_str());
        if url.is_empty() {
            if let Some(entry) = quotas.get_mut(provider_id.as_str()) {
                entry.url = None;
                if entry.token.as_deref().unwrap_or("").is_empty() {
                    quotas.shift_remove(provider_id.as_str());
                }
            }
        } else {
            quotas.entry(key).or_default().url = Some(url);
        }
    });
}

fn save_provider_quota_token(provider_id: &str, token: String, cx: &mut App) {
    let provider_id = provider_id.to_string();
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        let quotas = settings
            .agent
            .get_or_insert_default()
            .provider_quotas
            .get_or_insert_default();
        let key = Arc::<str>::from(provider_id.as_str());
        if token.is_empty() {
            if let Some(entry) = quotas.get_mut(provider_id.as_str()) {
                entry.token = None;
                if entry.url.as_deref().unwrap_or("").is_empty() {
                    quotas.shift_remove(provider_id.as_str());
                }
            }
        } else {
            quotas.entry(key).or_default().token = Some(token);
        }
    });
}

fn spawn_provider_quota_query(
    provider_id: String,
    via_cdp: bool,
    cx: &mut Context<SettingsWindow>,
) {
    let (url, token) = effective_quota(&provider_id, cx);
    let http_client = cx.http_client();
    let executor = cx.background_executor().clone();
    let cdp_url = AgentSettings::get_global(cx).browser_cdp_url.clone();

    cx.spawn(async move |this, cx| {
        let _report =
            agent::query_quota(http_client, executor, &cdp_url, &url, &token, via_cdp).await;
        this.update(cx, |_, cx| cx.notify()).ok();
    })
    .detach();
}

fn format_usage_totals(label: &str, totals: &agent::UsageTotals) -> String {
    if totals.is_empty() {
        return t!(
            "settings_ui.quota_management_page.usage_line_empty",
            label = label
        )
        .to_string();
    }
    t!(
        "settings_ui.quota_management_page.usage_line",
        label = label,
        requests = totals.requests,
        total = totals.total_tokens(),
        input = totals.input_tokens,
        output = totals.output_tokens,
        cache = totals.cache_read_input_tokens + totals.cache_creation_input_tokens
    )
    .to_string()
}

fn render_usage_section(_cx: &mut Context<SettingsWindow>) -> AnyElement {
    let snapshot = UsageLedger::snapshot();
    let today_label = t!("settings_ui.quota_management_page.usage_today");
    let last_7_days_label = t!("settings_ui.quota_management_page.usage_last_7_days");
    let session_label = t!("settings_ui.quota_management_page.usage_session");

    let model_lines: Vec<String> = snapshot
        .today_by_model
        .iter()
        .take(5)
        .map(|(model, totals)| {
            t!(
                "settings_ui.quota_management_page.usage_model_line",
                model = model,
                total = totals.total_tokens(),
                requests = totals.requests
            )
            .to_string()
        })
        .collect();

    v_flex()
        .w_full()
        .pt_4()
        .gap_1p5()
        .child(
            Label::new(t!("settings_ui.quota_management_page.usage_section_title"))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .child(Divider::horizontal().color(DividerColor::BorderFaded))
        .child(
            Label::new(format_usage_totals(today_label.as_ref(), &snapshot.today))
                .size(LabelSize::Small),
        )
        .child(
            Label::new(format_usage_totals(
                last_7_days_label.as_ref(),
                &snapshot.last_7_days,
            ))
            .size(LabelSize::Small),
        )
        .child(
            Label::new(format_usage_totals(
                session_label.as_ref(),
                &snapshot.session,
            ))
            .size(LabelSize::Small),
        )
        .children(
            model_lines
                .into_iter()
                .map(|line| Label::new(line).size(LabelSize::Small).color(Color::Muted)),
        )
        .into_any_element()
}

fn render_provider_header(
    provider_name: SharedString,
    icon: IconOrSvg,
    cx: &mut Context<SettingsWindow>,
) -> impl IntoElement {
    let icon = match icon {
        IconOrSvg::Svg(path) => Icon::from_external_svg(path),
        IconOrSvg::Icon(name) => Icon::new(name),
    }
    .color(Color::Muted);

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            h_flex().gap_1p5().child(icon).child(
                Label::new(provider_name)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .buffer_font(cx),
            ),
        )
        .child(Divider::horizontal().color(DividerColor::BorderFaded))
}

fn render_provider_quota_card(
    provider: &Arc<dyn LanguageModelProvider>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let provider_id = provider.id().0.to_string();
    let provider_name = provider.name().0;
    let settings = AgentSettings::get_global(cx);
    let own = settings
        .provider_quotas
        .get(&provider_id)
        .cloned()
        .unwrap_or_default();
    let global_url = settings.usage_quota_url.clone();
    let (effective_url, _) = effective_quota(&provider_id, cx);
    let has_url = !effective_url.is_empty();
    let report = best_cached_report(&effective_url);

    let url_placeholder: SharedString = if global_url.is_empty() {
        t!("settings_ui.quota_management_page.provider_url_placeholder").into()
    } else {
        global_url.clone().into()
    };

    let url_provider_id = provider_id.clone();
    let token_provider_id = provider_id.clone();
    let http_provider_id = provider_id.clone();
    let cdp_provider_id = provider_id;

    let mut report_rows: Vec<AnyElement> = Vec::new();
    if has_url {
        if let Some(report) = &report {
            for line in &report.lines {
                report_rows.push(
                    Label::new(line.clone())
                        .size(LabelSize::Small)
                        .into_any_element(),
                );
            }
            if let Some(error) = &report.error {
                report_rows.push(
                    Label::new(error.clone())
                        .size(LabelSize::Small)
                        .color(Color::Error)
                        .into_any_element(),
                );
            }
            let source_label = if report.source == "cdp" {
                t!("settings_ui.quota_management_page.source_cdp")
            } else {
                t!("settings_ui.quota_management_page.source_http")
            };
            report_rows.push(
                Label::new(source_label)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            );
        }
    }

    v_flex()
        .w_full()
        .pt_6()
        .gap_2()
        .child(render_provider_header(provider_name, provider.icon(), cx))
        .child(
            v_flex()
                .gap_1()
                .child(
                    Label::new(t!("settings_ui.quota_management_page.provider_url_label"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    SettingsInputField::new(format!("quota-url-{url_provider_id}"))
                        .with_initial_text(own.url.clone())
                        .with_placeholder(url_placeholder)
                        .with_buffer_font()
                        .display_confirm_button()
                        .confirm_on_focus_out()
                        .on_confirm(move |value, _window, cx| {
                            let url = value.unwrap_or_default().trim().to_string();
                            save_provider_quota_url(&url_provider_id, url, cx);
                        }),
                ),
        )
        .child(
            v_flex()
                .gap_1()
                .child(
                    Label::new(t!("settings_ui.quota_management_page.provider_token_label"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    SettingsInputField::new(format!("quota-token-{token_provider_id}"))
                        .with_initial_text(own.token.clone())
                        .with_placeholder(t!(
                            "settings_ui.quota_management_page.provider_token_placeholder"
                        ))
                        .with_buffer_font()
                        .display_confirm_button()
                        .confirm_on_focus_out()
                        .on_confirm(move |value, _window, cx| {
                            let token = value.unwrap_or_default().trim().to_string();
                            save_provider_quota_token(&token_provider_id, token, cx);
                        }),
                ),
        )
        .child(if has_url {
            h_flex()
                .gap_1()
                .child(
                    Button::new(
                        format!("quota-check-http-{http_provider_id}"),
                        t!("settings_ui.quota_management_page.check_quota"),
                    )
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |_this, _, _window, cx| {
                        spawn_provider_quota_query(http_provider_id.clone(), false, cx);
                    })),
                )
                .child(
                    Button::new(
                        format!("quota-check-cdp-{cdp_provider_id}"),
                        t!("settings_ui.quota_management_page.check_quota_via_cdp"),
                    )
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |_this, _, _window, cx| {
                        spawn_provider_quota_query(cdp_provider_id.clone(), true, cx);
                    })),
                )
                .into_any_element()
        } else {
            Label::new(t!("settings_ui.quota_management_page.not_configured"))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
        })
        .children(report_rows)
        .into_any_element()
}

pub(crate) fn render_quota_management_page(
    _settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let configured_ids: Vec<String> = AgentSettings::get_global(cx)
        .provider_quotas
        .keys()
        .cloned()
        .collect();
    let providers: Vec<Arc<dyn LanguageModelProvider>> = LanguageModelRegistry::read_global(cx)
        .providers()
        .into_iter()
        .filter(|provider| {
            provider.is_authenticated(cx) || configured_ids.contains(&provider.id().0.to_string())
        })
        .collect();

    let providers_section: AnyElement = if providers.is_empty() {
        Label::new(t!("settings_ui.quota_management_page.no_providers"))
            .size(LabelSize::Small)
            .color(Color::Muted)
            .into_any_element()
    } else {
        v_flex()
            .w_full()
            .children(
                providers
                    .iter()
                    .map(|provider| render_provider_quota_card(provider, cx)),
            )
            .into_any_element()
    };

    v_flex()
        .id("quota-management-page")
        .size_full()
        .px_8()
        .pb_16()
        .track_scroll(scroll_handle)
        .overflow_y_scroll()
        .child(render_usage_section(cx))
        .child(
            v_flex()
                .w_full()
                .pt_8()
                .gap_1p5()
                .child(
                    Label::new(t!(
                        "settings_ui.quota_management_page.providers_section_title"
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .child(Divider::horizontal().color(DividerColor::BorderFaded))
                .child(providers_section),
        )
        .into_any_element()
}
