use std::sync::Arc;

use agent::{QuotaQueryConfig, QuotaReport, UsageLedger, best_cached_report};
use agent_settings::AgentSettings;
use fs::Fs;
use gpui::{
    AnyElement, App, Context, ReadGlobal as _, ScrollHandle, SharedString, Window, prelude::*,
};
use language_model::{IconOrSvg, LanguageModel, LanguageModelProvider, LanguageModelRegistry};
use settings::{LanguageModelSelection, Settings as _, SettingsStore};
use ui::{
    Button, ButtonStyle, Checkbox, Color, ContextMenu, ContextMenuEntry, Divider, DividerColor,
    Icon, Label, LabelSize, PopoverMenu, ToggleState, prelude::*,
};
use zed_i18n::t;

use crate::{SettingsWindow, components::SettingsInputField};

fn provider_quota(provider_id: &str, cx: &App) -> agent_settings::ProviderQuotaSettings {
    AgentSettings::get_global(cx)
        .provider_quotas
        .get(provider_id)
        .cloned()
        .unwrap_or_default()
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
                let empty = entry.token.as_deref().unwrap_or("").is_empty()
                    && entry.script.as_deref().unwrap_or("").is_empty();
                if empty {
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
                let empty = entry.url.as_deref().unwrap_or("").is_empty()
                    && entry.script.as_deref().unwrap_or("").is_empty();
                if empty {
                    quotas.shift_remove(provider_id.as_str());
                }
            }
        } else {
            quotas.entry(key).or_default().token = Some(token);
        }
    });
}

fn save_provider_quota_script(provider_id: &str, script: String, cx: &mut App) {
    let provider_id = provider_id.to_string();
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        let quotas = settings
            .agent
            .get_or_insert_default()
            .provider_quotas
            .get_or_insert_default();
        let key = Arc::<str>::from(provider_id.as_str());
        quotas.entry(key).or_default().script = Some(script);
    });
}

fn clear_provider_quota_script(provider_id: &str, cx: &mut App) {
    let provider_id = provider_id.to_string();
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        let Some(quotas) = settings
            .agent
            .get_or_insert_default()
            .provider_quotas
            .get_or_insert_default()
            .get_mut(provider_id.as_str())
        else {
            return;
        };
        quotas.script = None;
    });
}

fn save_quota_ai_parse(enabled: bool, cx: &mut App) {
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        settings.agent.get_or_insert_default().quota_ai_parse = Some(enabled);
    });
}

fn save_quota_parser_model(model: Option<(String, String)>, cx: &mut App) {
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        settings.agent.get_or_insert_default().quota_parser_model =
            model.map(|(provider, model)| LanguageModelSelection {
                provider: provider.into(),
                model,
                enable_thinking: false,
                effort: None,
                speed: None,
            });
    });
}

fn resolve_quota_parser_model(cx: &mut App) -> Option<LanguageModel> {
    let selection = AgentSettings::get_global(cx).quota_parser_model.clone();
    match selection {
        Some(selection) => {
            let selected = language_model::SelectedModel {
                provider: selection.provider.0.clone().into(),
                model: selection.model.clone().into(),
            };
            LanguageModelRegistry::global(cx)
                .update(cx, |registry, cx| registry.select_model(&selected, cx))
                .or_else(|| LanguageModelRegistry::read_global(cx).default_model())
        }
        None => LanguageModelRegistry::read_global(cx).default_model(),
    }
}

fn spawn_provider_quota_query(
    provider_id: String,
    via_cdp: bool,
    regenerate_script: bool,
    cx: &mut Context<SettingsWindow>,
) {
    let settings = AgentSettings::get_global(cx);
    let quota = settings
        .provider_quotas
        .get(&provider_id)
        .cloned()
        .unwrap_or_default();
    let ai_parse = settings.quota_ai_parse;
    let cdp_url = settings.browser_cdp_url.clone();
    let http_client = cx.http_client();
    let executor = cx.background_executor().clone();
    let model = if via_cdp && ai_parse {
        resolve_quota_parser_model(cx)
    } else {
        None
    };
    let config = QuotaQueryConfig {
        cdp_url,
        url: quota.url,
        token: quota.token,
        ai_parse,
        script: (!quota.script.trim().is_empty()).then_some(quota.script),
        regenerate_script,
    };

    cx.spawn(async move |this, cx| {
        let result =
            agent::query_quota(http_client, executor, config, via_cdp, model, Some(cx)).await;
        let new_script = result.new_script;
        this.update(cx, |_this, cx| {
            if let Some(script) = new_script {
                save_provider_quota_script(&provider_id, script, cx);
            }
            cx.notify();
        })
        .ok();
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

fn source_label(report: &QuotaReport) -> SharedString {
    match report.source.as_str() {
        "http" => t!("settings_ui.quota_management_page.source_http").into(),
        "cdp" => t!("settings_ui.quota_management_page.source_cdp").into(),
        "cdp-json" => t!("settings_ui.quota_management_page.source_cdp_json").into(),
        "cdp-page" => t!("settings_ui.quota_management_page.source_cdp_page").into(),
        "cdp-ai" => t!("settings_ui.quota_management_page.source_cdp_ai").into(),
        "cdp-script" => t!("settings_ui.quota_management_page.source_cdp_script").into(),
        _ => report.source.clone().into(),
    }
}

fn render_quota_parser_model_selector(cx: &mut Context<SettingsWindow>) -> AnyElement {
    let settings = AgentSettings::get_global(cx);
    let current = settings.quota_parser_model.clone();
    let default_model = LanguageModelRegistry::read_global(cx).default_model();
    let label: SharedString = match &current {
        Some(selection) => format!("{}/{}", selection.provider.0, selection.model).into(),
        None => match default_model {
            Some(model) => t!(
                "settings_ui.quota_management_page.follow_default_with",
                model = format!("{}/{}", model.provider_id().0, model.id().0)
            )
            .into(),
            None => t!("settings_ui.quota_management_page.follow_default_model").into(),
        },
    };

    let mut entries: Vec<(String, String, SharedString)> = Vec::new();
    for provider in LanguageModelRegistry::read_global(cx).providers() {
        if !provider.is_authenticated(cx) {
            continue;
        }
        let provider_name = provider.name().0;
        for model in provider.provided_models(cx) {
            entries.push((
                model.provider_id().0.to_string(),
                model.id().0.to_string(),
                format!("{} · {}", provider_name, model.name().0).into(),
            ));
        }
    }

    PopoverMenu::new("quota-parser-model-menu")
        .trigger(
            Button::new("quota-parser-model", label)
                .style(ButtonStyle::Outlined)
                .label_size(LabelSize::Small),
        )
        .anchor(gpui::Anchor::TopLeft)
        .menu(move |window, cx| {
            let entries = entries.clone();
            Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                let mut menu = menu.item(
                    ContextMenuEntry::new(t!(
                        "settings_ui.quota_management_page.follow_default_model"
                    ))
                    .handler(|_window, cx| {
                        save_quota_parser_model(None, cx);
                    }),
                );
                for (provider, model, display) in entries.iter() {
                    let provider = provider.clone();
                    let model = model.clone();
                    menu = menu.item(ContextMenuEntry::new(display.clone()).handler(
                        move |_window, cx| {
                            save_quota_parser_model(Some((provider.clone(), model.clone())), cx);
                        },
                    ));
                }
                menu
            }))
        })
        .into_any_element()
}

fn render_ai_parse_section(cx: &mut Context<SettingsWindow>) -> AnyElement {
    let ai_parse = AgentSettings::get_global(cx).quota_ai_parse;

    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            Checkbox::new(
                "quota-ai-parse",
                if ai_parse {
                    ToggleState::Selected
                } else {
                    ToggleState::Unselected
                },
            )
            .label(t!("settings_ui.quota_management_page.ai_parse_label"))
            .on_click(cx.listener(|_this, state: &ToggleState, _window, cx| {
                save_quota_ai_parse(*state == ToggleState::Selected, cx);
            })),
        )
        .child(
            Label::new(t!("settings_ui.quota_management_page.ai_parse_description"))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .when(ai_parse, |this| {
            this.child(
                h_flex()
                    .gap_2()
                    .child(
                        Label::new(t!("settings_ui.quota_management_page.parser_model_label"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(render_quota_parser_model_selector(cx)),
            )
        })
        .into_any_element()
}

fn render_provider_quota_card(
    provider: &Arc<dyn LanguageModelProvider>,
    ai_parse: bool,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let provider_id = provider.id().0.to_string();
    let provider_name = provider.name().0;
    let own = provider_quota(&provider_id, cx);
    let has_url = !own.url.is_empty();
    let has_script = !own.script.trim().is_empty();
    let report = best_cached_report(&own.url);

    let url_provider_id = provider_id.clone();
    let token_provider_id = provider_id.clone();
    let http_provider_id = provider_id.clone();
    let cdp_provider_id = provider_id.clone();
    let regenerate_provider_id = provider_id.clone();
    let clear_script_provider_id = provider_id;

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
            report_rows.push(
                Label::new(source_label(report))
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .into_any_element(),
            );
        }
    }

    let script_status: SharedString = if has_script {
        t!("settings_ui.quota_management_page.script_status_saved").into()
    } else {
        t!("settings_ui.quota_management_page.script_status_none").into()
    };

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
                        .with_placeholder(t!(
                            "settings_ui.quota_management_page.provider_url_placeholder"
                        ))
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
                .flex_wrap()
                .child(
                    Button::new(
                        format!("quota-check-http-{http_provider_id}"),
                        t!("settings_ui.quota_management_page.check_quota"),
                    )
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |_this, _, _window, cx| {
                        spawn_provider_quota_query(http_provider_id.clone(), false, false, cx);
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
                        spawn_provider_quota_query(cdp_provider_id.clone(), true, false, cx);
                    })),
                )
                .when(ai_parse, |this| {
                    this.child(
                        Button::new(
                            format!("quota-regenerate-script-{regenerate_provider_id}"),
                            t!("settings_ui.quota_management_page.regenerate_script"),
                        )
                        .style(ButtonStyle::Outlined)
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(
                            move |_this, _, _window, cx| {
                                spawn_provider_quota_query(
                                    regenerate_provider_id.clone(),
                                    true,
                                    true,
                                    cx,
                                );
                            },
                        )),
                    )
                })
                .when(has_script, |this| {
                    this.child(
                        Button::new(
                            format!("quota-clear-script-{clear_script_provider_id}"),
                            t!("settings_ui.quota_management_page.clear_script"),
                        )
                        .style(ButtonStyle::Outlined)
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(
                            move |_this, _, _window, cx| {
                                clear_provider_quota_script(&clear_script_provider_id, cx);
                            },
                        )),
                    )
                })
                .into_any_element()
        } else {
            Label::new(t!("settings_ui.quota_management_page.not_configured"))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
        })
        .child(
            Label::new(script_status)
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .children(report_rows)
        .into_any_element()
}

pub(crate) fn render_quota_management_page(
    _settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let ai_parse = AgentSettings::get_global(cx).quota_ai_parse;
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
                    .map(|provider| render_provider_quota_card(provider, ai_parse, cx)),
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
                        "settings_ui.quota_management_page.ai_parse_section_title"
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .child(Divider::horizontal().color(DividerColor::BorderFaded))
                .child(render_ai_parse_section(cx)),
        )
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
