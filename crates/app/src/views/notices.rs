//! Timeline notices' icons and "Learn more" dialogs. What they say is
//! `signal_backend::notice_text`, shared with the terminal app.

pub use signal_backend::notice_text::{notice_text, profile_change_text};
use signal_store::Notice;

/// The icon Desktop's `SystemMessage` shows beside a notice, for the
/// notices that have one here.
pub fn notice_icon(notice: &Notice) -> Option<gpui_kit::assets::IconName> {
    use gpui_kit::assets::IconName;
    Some(match notice {
        // Desktop's `profile` icon.
        Notice::ProfileNameChanged { .. } => IconName::User,
        Notice::NumberChanged { .. } => IconName::Phone,
        // `arrow-clockwise`.
        Notice::SessionRefreshed => IconName::RotateCcw,
        // `info-circle`.
        Notice::DeliveryIssue { .. } => IconName::Info,
        Notice::UnsupportedMessage { .. } => IconName::CircleAlert,
        // `verified` and `verified-not`.
        Notice::Verified { verified: true, .. } => IconName::BadgeCheck,
        Notice::Verified { verified: false, .. } => IconName::CircleAlert,
        _ => return None,
    })
}

/// Desktop's `ChatSessionRefreshedDialog` and `DeliveryIssueDialog`
/// support pages.
const CHAT_REFRESHED_SUPPORT: &str = "https://support.signal.org/hc/requests/new?desktop&chat_refreshed";
const DELIVERY_ISSUE_SUPPORT: &str = "https://support.signal.org/hc/articles/4404859745690";

/// Desktop's "Learn More" dialog for a chat session refreshed notice
/// (`ChatSessionRefreshedDialog`): what happened, "Contact Support" and OK.
pub fn open_session_refreshed(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    learn_more_dialog(
        "Chat session refreshed",
        "Signal uses end-to-end encryption and it may need to refresh your chat session sometimes. This doesn\u{2019}t affect your chat\u{2019}s security but you may have missed a message from this contact and you can ask them to resend it.".into(),
        ("Contact Support", CHAT_REFRESHED_SUPPORT),
        window,
        cx,
    );
}

/// Desktop's `DeliveryIssueDialog`: `sender` by name, in a group or not.
pub fn open_delivery_issue(sender: &str, group: bool, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    let summary = if group {
        format!("A message, sticker, reaction, read receipt or media couldn\u{2019}t be delivered to you from {sender} in this chat.")
    } else {
        format!(
            "A message, sticker, reaction, read receipt or media couldn\u{2019}t be delivered to you from {sender}. They may have tried sending it to you directly, or in a group."
        )
    };
    learn_more_dialog("Delivery Issue", summary, ("Learn More", DELIVERY_ISSUE_SUPPORT), window, cx);
}

fn learn_more_dialog(
    title: &'static str,
    summary: String,
    (link_label, url): (&'static str, &'static str),
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::component::button::{Button, ButtonVariants as _};
    use gpui_kit::component::dialog::DialogFooter;
    use gpui_kit::prelude::*;
    crate::views::common::open_dialog(window, cx, move |dialog, _, cx| {
        let palette = crate::theme::Palette::get(cx);
        dialog
            .title(title)
            .w(gpui_kit::px(400.))
            .child(
                gpui_kit::div()
                    .debug_selector(move || format!("learn-more-{title}"))
                    .text_sm()
                    .text_center()
                    .text_color(palette.text_secondary)
                    .child(summary.clone()),
            )
            .footer(
                DialogFooter::new()
                    .child(Button::new("learn-more-link").label(link_label).outline().on_click(move |_, _, cx| cx.open_url(url)))
                    .child(Button::new("learn-more-ok").label("OK").primary().on_click(|_, window, cx| window.close_all_dialogs(cx))),
            )
    });
}
