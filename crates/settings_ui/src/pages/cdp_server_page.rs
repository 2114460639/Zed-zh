use std::sync::{LazyLock, Mutex};

use agent_settings::AgentSettings;
use fs::Fs;
use futures::AsyncReadExt as _;
use gpui::{AnyElement, App, Context, ReadGlobal as _, ScrollHandle, Window, prelude::*};
use http_client::AsyncBody;
use settings::{Settings as _, SettingsStore};
use ui::{Button, ButtonStyle, Color, Divider, DividerColor, Label, LabelSize, prelude::*};
use zed_i18n::t;

use crate::{SettingsWindow, components::SettingsInputField};

#[derive(Clone)]
struct CdpTestResult {
    ok: bool,
    message: String,
}

static TEST_RESULT: LazyLock<Mutex<Option<CdpTestResult>>> = LazyLock::new(|| Mutex::new(None));

fn save_cdp_url(url: String, cx: &mut App) {
    *TEST_RESULT.lock().unwrap() = None;
    SettingsStore::global(cx).update_settings_file(<dyn Fs>::global(cx), move |settings, _| {
        let agent = settings.agent.get_or_insert_default();
        if url.is_empty() {
            agent.browser_cdp_url = None;
        } else {
            agent.browser_cdp_url = Some(url);
        }
    });
}

fn test_cdp_connection(url: String, cx: &mut Context<SettingsWindow>) {
    let http_client = cx.http_client();
    let cdp_url = url.trim().trim_end_matches('/').to_string();
    if cdp_url.is_empty() {
        return;
    }
    let request_url = format!("{cdp_url}/json/version");
    cx.spawn(async move |this, cx| {
        let result = async {
            let mut response = http_client
                .get(&request_url, AsyncBody::default(), true)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let status = response.status();
            let mut body = Vec::new();
            response
                .body_mut()
                .read_to_end(&mut body)
                .await
                .map_err(|error| format!("{error:#}"))?;
            let body = String::from_utf8_lossy(&body).into_owned();
            if !status.is_success() {
                return Err(format!("HTTP {}", status.as_u16()));
            }
            let value: serde_json::Value =
                serde_json::from_str(&body).map_err(|error| format!("{error}"))?;
            let browser = value
                .get("Browser")
                .and_then(|browser| browser.as_str())
                .unwrap_or("Chromium")
                .to_string();
            Ok(browser)
        }
        .await;

        *TEST_RESULT.lock().unwrap() = Some(match result {
            Ok(browser) => CdpTestResult {
                ok: true,
                message: browser,
            },
            Err(error) => CdpTestResult {
                ok: false,
                message: error,
            },
        });
        this.update(cx, |_, cx| cx.notify()).ok();
    })
    .detach();
}

pub(crate) fn render_cdp_server_page(
    _settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    _window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let configured = AgentSettings::get_global(cx).browser_cdp_url.clone();
    let test_result = TEST_RESULT.lock().unwrap().clone();
    let url_for_test = configured.clone();

    v_flex()
        .id("cdp-server-page")
        .size_full()
        .px_8()
        .pt_4()
        .pb_16()
        .gap_2()
        .track_scroll(scroll_handle)
        .overflow_y_scroll()
        .child(
            Label::new(t!("settings_ui.cdp_server_page.url_label"))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .child(
            SettingsInputField::new("cdp-server-url")
                .with_initial_text(configured.clone())
                .with_placeholder(t!("settings_ui.cdp_server_page.url_placeholder"))
                .with_buffer_font()
                .display_confirm_button()
                .confirm_on_focus_out()
                .on_confirm(move |value, _window, cx| {
                    let url = value.unwrap_or_default().trim().to_string();
                    save_cdp_url(url, cx);
                }),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Button::new(
                        "cdp-server-test",
                        t!("settings_ui.cdp_server_page.test_connection"),
                    )
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(move |_this, _, _window, cx| {
                        test_cdp_connection(url_for_test.clone(), cx);
                    })),
                )
                .when_some(test_result, |this, result| {
                    this.child(
                        Label::new(if result.ok {
                            t!(
                                "settings_ui.cdp_server_page.connected",
                                browser = result.message
                            )
                            .to_string()
                        } else {
                            t!("settings_ui.cdp_server_page.failed", error = result.message)
                                .to_string()
                        })
                        .size(LabelSize::Small)
                        .color(if result.ok {
                            Color::Success
                        } else {
                            Color::Error
                        }),
                    )
                }),
        )
        .child(Divider::horizontal().color(DividerColor::BorderFaded))
        .child(
            Label::new(t!("settings_ui.cdp_server_page.help"))
                .size(LabelSize::Small)
                .color(Color::Muted),
        )
        .into_any_element()
}
