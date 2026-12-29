//! Desktop's sticker manager (`ts/components/stickers/StickerManager.dom.tsx`,
//! `StickerManagerHeader`, `StickerManagerPackRow`) and the pack preview
//! (`StickerPreviewModal.dom.tsx`). Desktop shows the manager as a panel of
//! the open chat; here it's a dialog. Installed packs are reordered with
//! a pack's menu (Move up, Move down) where Desktop drags them. With
//! `stickerPackHiding` on, a "Shared With You" pack's menu has Hide
//! (Desktop commits 5edf85d and 8049395), and "Hidden sticker packs" lists
//! those hidden, to unhide (commit 3079fc87).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{
    Anchor, AnyElement, App, Entity, FontWeight, SharedString, TestSupportExt as _, Window, anchored, div, img, px,
};
use signal_backend::Command;
use signal_backend::stickers::StickerPackSummary;

use crate::state::{AppState, StickerPreview};
use crate::theme::Palette;
use crate::views::common::ClosedByClick;

/// Desktop's manager tabs (`StickerManagerTabType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    All,
    MyStickers,
}

/// The installed packs' order after moving one up, and after moving it
/// down (each `None` where it can't move).
type Moves = (Option<Vec<Vec<u8>>>, Option<Vec<Vec<u8>>>);

/// Desktop's `UninstallWarning` dialog (as of commit 5edf85d).
const REMOVE_WARNING: &str = "This will remove the sticker pack. You can't add it again without a link or sticker message.";

/// What a pack's row and its menu offer besides opening it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowKind {
    /// Artist Series and installed packs: Add or Remove.
    Plain,
    /// "Shared With You" with `stickerPackHiding` on: Hide too.
    Hideable,
    /// A hidden pack: only Unhide (Desktop's `isInstallEnabled: false`).
    Hidden,
}

fn cover(pack: &StickerPackSummary, size: f32, palette: Palette) -> AnyElement {
    match &pack.cover {
        Some(path) => crate::image_cache::shared(img(path.clone()).size_full().object_fit(gpui_kit::ObjectFit::Contain)).size(px(size)).flex_none().into_any_element(),
        None => div().size(px(size)).flex_none().rounded_md().bg(palette.row_hover).into_any_element(),
    }
}

/// Desktop's uninstall: a blessed pack goes at once; another asks first.
fn uninstall(state: Entity<AppState>, pack: StickerPackSummary, window: &mut Window, cx: &mut App) {
    if pack.blessed {
        state.read(cx).send(Command::UninstallStickerPack { id: pack.id, key: pack.key });
        return;
    }
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, pack) = (state.clone(), pack.clone());
        alert.title("Remove Sticker Pack?").description(REMOVE_WARNING).confirm().ok_text("Remove").ok_variant(ButtonVariant::Danger).on_ok(
            move |_, _, cx| {
                state.read(cx).send(Command::UninstallStickerPack { id: pack.id.clone(), key: pack.key.clone() });
                true
            },
        )
    });
}

/// Desktop's `HidePackDialog`: hiding a received pack, once confirmed.
pub fn confirm_hide(state: Entity<AppState>, pack: StickerPackSummary, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, pack) = (state.clone(), pack.clone());
        alert
            .title("Hide Sticker Pack?")
            .description("This will hide the sticker pack from your available packs.")
            .confirm()
            .ok_text("Hide")
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                hide(state.clone(), pack.clone(), window, cx);
                true
            })
    });
}

/// Hides a pack (uninstalling it first if it's installed) and says so,
/// with Undo (Desktop's `StickerPackHidden` toast). Undo unhides it but
/// doesn't install it again, as in Desktop.
fn hide(state: Entity<AppState>, pack: StickerPackSummary, window: &mut Window, cx: &mut App) {
    state.read(cx).send(Command::HideStickerPack { id: pack.id.clone(), key: pack.key.clone() });
    let id = pack.id;
    let toast = Notification::new()
        .message("Sticker pack hidden")
        .action(move |_, _, _| {
            let (state, id) = (state.clone(), id.clone());
            Button::new("sticker-hidden-undo").label("Undo").ghost().small().on_click(move |_, _, cx| {
                state.read(cx).send(Command::UnhideStickerPack { id: id.clone() });
            })
        })
        // An action keeps a toast up; Desktop's goes after a while.
        .autohide(true);
    window.push_notification(toast, cx);
}

/// One pack's row (`StickerManagerPackRow`): opens the pack; Install, or
/// Installed; its [`RowKind`]'s items on right-click; in My Stickers, moves.
fn pack_row(
    id: SharedString,
    pack: &StickerPackSummary,
    install_button: bool,
    moves: Option<Moves>,
    kind: RowKind,
    state: &Entity<AppState>,
    palette: Palette,
) -> AnyElement {
    let title = if pack.title.is_empty() { "Sticker Pack".to_owned() } else { pack.title.clone() };
    let (open_state, open_id, open_key) = (state.clone(), pack.id.clone(), pack.key.clone());
    let (menu_state, menu_pack) = (state.clone(), pack.clone());
    let control = install_button.then(|| {
        let (state, pack) = (state.clone(), pack.clone());
        Button::new(SharedString::from(format!("{id}-install")))
            .small()
            .outline()
            .when(pack.installed, |b| b.icon(IconName::Check).disabled(true).tooltip("Installed"))
            .when(!pack.installed, |b| b.icon(IconName::Plus).tooltip("Install"))
            .on_click(move |_, _, cx| state.read(cx).send(Command::InstallStickerPack { id: pack.id.clone(), key: pack.key.clone() }))
    });
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_3()
        .py_1p5()
        .px_2()
        .rounded_md()
        .cursor_pointer()
        .hover(|d| d.bg(palette.row_hover))
        .on_click(move |_, _, cx| open_state.update(cx, |s, cx| s.open_sticker_pack(open_id.clone(), open_key.clone(), cx)))
        .child(cover(pack, 48., palette))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_sm()
                        .child(div().truncate().child(title))
                        .when(pack.blessed, |d| d.child(crate::views::common::official_badge(palette))),
                )
                .child(div().text_xs().text_color(palette.text_secondary).truncate().child(pack.author.clone())),
        )
        .children(control)
        .test_support()
        .context_menu(move |menu, _, _| {
            let mut menu = menu;
            if let Some((up, down)) = &moves {
                for (label, order) in [("Move up", up), ("Move down", down)] {
                    if let Some(order) = order.clone() {
                        let state = menu_state.clone();
                        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| state.read(cx).send(Command::OrderStickerPacks(order.clone()))));
                    }
                }
            }
            let (state, pack) = (menu_state.clone(), menu_pack.clone());
            if kind == RowKind::Hidden {
                return menu.item(
                    PopupMenuItem::new("Unhide").on_click(move |_, _, cx| state.read(cx).send(Command::UnhideStickerPack { id: pack.id.clone() })),
                );
            }
            let menu = if pack.installed {
                menu.item(PopupMenuItem::new("Remove").on_click(move |_, window, cx| uninstall(state.clone(), pack.clone(), window, cx)))
            } else {
                menu.item(PopupMenuItem::new("Add").on_click(move |_, _, cx| {
                    state.read(cx).send(Command::InstallStickerPack { id: pack.id.clone(), key: pack.key.clone() })
                }))
            };
            if kind != RowKind::Hideable {
                return menu;
            }
            let (state, pack) = (menu_state.clone(), menu_pack.clone());
            menu.item(PopupMenuItem::new("Hide").on_click(move |_, window, cx| confirm_hide(state.clone(), pack.clone(), window, cx)))
        })
        .into_any_element()
}

/// Opens Desktop's sticker manager.
pub fn open(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    state.read(cx).send(Command::LoadStickerManager);
    let tab = cx.new(|_| Tab::default());
    let show_hidden = cx.new(|_| false);
    crate::views::common::open_dialog(window, cx, move |dialog, _, cx| {
        let palette = Palette::get(cx);
        let current = *tab.read(cx);
        let view = state.read(cx).sticker_manager.clone().unwrap_or_default();
        let hiding = state.read(cx).remote_config().sticker_pack_hiding();
        let tab_button = |id: &'static str, label: &'static str, which: Tab| {
            let tab = tab.clone();
            Button::new(id).label(label).small().map(|b| if current == which { b.primary() } else { b.ghost() }).on_click(move |_, window, cx| {
                tab.update(cx, |t, _| *t = which);
                window.refresh();
            })
        };
        let heading = |text: &'static str| div().mt_2().text_sm().font_weight(FontWeight::SEMIBOLD).child(text);
        let body = match current {
            Tab::All => {
                let blessed: Vec<AnyElement> = view
                    .blessed
                    .iter()
                    .enumerate()
                    .map(|(ix, p)| pack_row(format!("sticker-blessed-{ix}").into(), p, true, None, RowKind::Plain, &state, palette))
                    .collect();
                let received: Vec<AnyElement> = view
                    .received
                    .iter()
                    .enumerate()
                    .map(|(ix, p)| pack_row(format!("sticker-received-{ix}").into(), p, true, None, if hiding { RowKind::Hideable } else { RowKind::Plain }, &state, palette))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(heading("Signal Artist Series"))
                    .when(blessed.is_empty(), |d| {
                        d.child(div().text_xs().text_color(palette.text_secondary).child("No Signal Artist stickers available"))
                    })
                    .children(blessed)
                    .when(!received.is_empty(), |d| {
                        d.child(heading("Shared With You"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.text_secondary)
                                    .child("When you receive a sticker from someone, the sticker pack will appear here."),
                            )
                            .children(received)
                    })
                    .when(hiding && !view.hidden.is_empty(), |d| {
                        let (shown, show_hidden) = (*show_hidden.read(cx), show_hidden.clone());
                        d.child(
                            div()
                                .id("sticker-hidden-packs")
                                .debug_selector(|| "sticker-hidden-packs".into())
                                .mt_2()
                                .flex()
                                .items_center()
                                .justify_between()
                                .pr_2()
                                .cursor_pointer()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Hidden sticker packs")
                                .child(Icon::new(if shown { IconName::ChevronUp } else { IconName::ChevronDown }).size_4())
                                .on_click(move |_, window, cx| {
                                    show_hidden.update(cx, |shown, _| *shown = !*shown);
                                    window.refresh();
                                })
                                .test_support(),
                        )
                        .when(shown, |d| {
                            d.children(view.hidden.iter().enumerate().map(|(ix, p)| {
                                pack_row(format!("sticker-hidden-{ix}").into(), p, false, None, RowKind::Hidden, &state, palette)
                            }))
                        })
                    })
                    .into_any_element()
            }
            Tab::MyStickers if view.installed.is_empty() => {
                let tab = tab.clone();
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .py_8()
                    .child(div().text_sm().text_color(palette.text_secondary).child("No sticker packs, add stickers to send to your friends."))
                    .child(Button::new("sticker-add-stickers").label("Add stickers").outline().on_click(move |_, window, cx| {
                        tab.update(cx, |t, _| *t = Tab::All);
                        window.refresh();
                    }))
                    .into_any_element()
            }
            Tab::MyStickers => {
                let ids: Vec<Vec<u8>> = view.installed.iter().map(|p| p.id.clone()).collect();
                let moved = |from: usize, to: usize| {
                    let mut order = ids.clone();
                    let id = order.remove(from);
                    order.insert(to, id);
                    order
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(view.installed.iter().enumerate().map(|(ix, p)| {
                        let up = (ix > 0).then(|| moved(ix, ix - 1));
                        let down = (ix + 1 < ids.len()).then(|| moved(ix, ix + 1));
                        pack_row(format!("sticker-installed-{ix}").into(), p, false, Some((up, down)), RowKind::Plain, &state, palette)
                    }))
                    .into_any_element()
            }
        };
        dialog.title("Stickers").w(px(480.)).child(
            div()
                .debug_selector(|| "sticker-manager".into())
                .flex()
                .flex_col()
                .gap_2()
                .child(div().flex().justify_center().gap_2().child(tab_button("sticker-tab-all", "All", Tab::All)).child(tab_button(
                    "sticker-tab-mine",
                    "My Stickers",
                    Tab::MyStickers,
                )))
                .child(div().id("sticker-manager-list").max_h(px(460.)).overflow_y_scroll().child(body)),
        )
    });
}

/// Which of the preview's stickers has its details open, and the click
/// that closed them.
#[derive(Default)]
struct Detail {
    open: Option<u32>,
    closed_by: ClosedByClick,
}

/// One sticker of the preview. With `stickerFavorites` on, a click shows
/// its details above it (Desktop's `StickerButton` popover, commit 4cbe353):
/// the sticker large, the pack's title and author, and "Remove from
/// Favorites" for a favorite or "Add to Favorites" when the pack is
/// installed, either of which closes them.
fn preview_sticker(
    state: &Entity<AppState>,
    pack: &StickerPackSummary,
    sticker: &signal_backend::StickerView,
    detail: &Rc<RefCell<Detail>>,
    palette: Palette,
    cx: &App,
) -> AnyElement {
    // Through the shared cache: its preview floats (`deferred`), outside every
    // other.
    let image = |size: f32| {
        crate::image_cache::shared(img(sticker.path.clone()).size_full().object_fit(gpui_kit::ObjectFit::Contain)).size(px(size))
    };
    let app = state.read(cx);
    if !app.remote_config().sticker_favorites() {
        return image(72.).into_any_element();
    }
    let id = sticker.id;
    let open = detail.borrow().open == Some(id);
    let favorite = app.favorite_sticker_ids.contains(&(pack.id.clone(), id));
    let action = if favorite {
        Some(("Remove from Favorites", IconName::StarOff))
    } else {
        pack.installed.then_some(("Add to Favorites", IconName::Star))
    };
    let toggle = {
        let detail = detail.clone();
        move |click: &gpui_kit::ClickEvent, window: &mut Window, _: &mut App| {
            let mut detail = detail.borrow_mut();
            if detail.closed_by.take(click) {
                return;
            }
            detail.open = if detail.open == Some(id) { None } else { Some(id) };
            window.refresh();
        }
    };
    let card = || {
        let close = detail.clone();
        div()
            .id(SharedString::from(format!("sticker-detail-{id}")))
            .debug_selector(move || format!("sticker-detail-{id}"))
            // The card is the sticker's child: a click in it isn't one on
            // the sticker, which would open it again.
            .on_click(|_, _, cx| cx.stop_propagation())
            .w(px(296.))
            .p_2()
            .flex()
            .flex_col()
            .items_center()
            .rounded_3xl()
            .shadow_lg()
            .bg(palette.popover)
            .on_mouse_down_out(move |event, window, _| {
                let mut detail = close.borrow_mut();
                detail.closed_by.record(event);
                detail.open = None;
                window.refresh();
            })
            .child(image(256.))
            .child(
                div()
                    .mt_1()
                    .mb_3p5()
                    .text_sm()
                    .text_color(palette.text_secondary)
                    .child(format!("{}\u{a0}·\u{a0}{}", pack.title, pack.author)),
            )
            .children(action.map(|(label, icon)| {
                let (state, detail) = (state.clone(), detail.clone());
                let (pack_id, pack_key) = (pack.id.clone(), pack.key.clone());
                Button::new(SharedString::from(format!("sticker-detail-favorite-{id}")))
                    .label(label)
                    .icon(icon)
                    .ghost()
                    .w_full()
                    .on_click(move |_, window, cx| {
                        state.read(cx).send(Command::SetStickerFavorite {
                            pack_id: pack_id.clone(),
                            pack_key: pack_key.clone(),
                            sticker_id: id,
                            favorite: !favorite,
                        });
                        detail.borrow_mut().open = None;
                        window.refresh();
                    })
            }))
    };
    div()
        .id(SharedString::from(format!("sticker-preview-sticker-{id}")))
        .debug_selector(move || format!("sticker-preview-sticker-{id}"))
        .relative()
        .rounded_2xl()
        .cursor_pointer()
        .when(open, |d| d.bg(palette.row_hover))
        .on_click(toggle)
        .child(image(72.))
        .when(open, |d| {
            // Desktop's popover: above the sticker, 11px off it.
            d.child(div().absolute().top_0().left(px(36.)).child(
                crate::views::common::floating(
                    anchored()
                        .anchor(Anchor::BottomCenter)
                        .offset(gpui_kit::point(px(0.), px(-11.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(card()),
                ),
            ))
        })
        .into_any_element()
}

/// Desktop's `StickerPreviewModal` for the pack `AppState::open_sticker_pack`
/// opened: loading, the error, or the pack with Link, Remove and Add
/// Stickers.
pub fn open_preview(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let detail = Rc::new(RefCell::new(Detail::default()));
    crate::views::common::open_dialog(window, cx, move |dialog, _, cx| {
        let palette = Palette::get(cx);
        let preview = state.read(cx).sticker_preview.clone();
        let dialog = dialog.title("Sticker Pack").w(px(440.));
        match preview {
            None | Some(StickerPreview::Loading(_)) => {
                dialog.child(div().debug_selector(|| "sticker-preview-loading".into()).flex().justify_center().py_6().child(Spinner::new().large()))
            }
            Some(StickerPreview::Failed(error)) => dialog.child(
                div().debug_selector(|| "sticker-preview-error".into()).px_6().py_6().text_center().text_color(palette.danger).child(error),
            ),
            Some(StickerPreview::Ready(preview)) => {
                let pack = preview.pack.clone();
                let count = if pack.sticker_count == 1 { "1 sticker".to_owned() } else { format!("{} stickers", pack.sticker_count) };
                let link = signal_backend::stickers::pack_link(&pack.id, &pack.key);
                let remove = pack.installed.then(|| {
                    let (state, pack) = (state.clone(), pack.clone());
                    Button::new("sticker-preview-remove").label("Remove").outline().small().icon(IconName::Minus).on_click(move |_, window, cx| {
                        uninstall(state.clone(), pack.clone(), window, cx)
                    })
                });
                let body = div()
                    .debug_selector(|| "sticker-preview".into())
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(cover(&pack, 80., palette))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(pack.title.clone())
                            .when(pack.blessed, |d| d.child(crate::views::common::official_badge(palette))),
                    )
                    .child(div().text_sm().text_color(palette.text_secondary).child(pack.author.clone()))
                    .child(div().text_sm().text_color(palette.text_secondary).child(count))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Button::new("sticker-preview-link").label("Link").outline().small().icon(IconName::Link).on_click(
                                move |_, window, cx| {
                                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(link.clone()));
                                    window.push_notification(Notification::new().message("Link copied"), cx);
                                },
                            ))
                            .children(remove),
                    )
                    .child(div().id("sticker-preview-grid").max_h(px(320.)).overflow_y_scroll().child(
                        div().flex().flex_wrap().gap_2().justify_center().children(
                            preview.stickers.iter().map(|sticker| preview_sticker(&state, &pack, sticker, &detail, palette, cx)),
                        ),
                    ));
                let install = (!pack.installed).then(|| {
                    let (state, pack) = (state.clone(), pack.clone());
                    Button::new("sticker-preview-install").label("Add Stickers").primary().on_click(move |_, _, cx| {
                        state.read(cx).send(Command::InstallStickerPack { id: pack.id.clone(), key: pack.key.clone() })
                    })
                });
                dialog.child(body).footer(DialogFooter::new().children(install))
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::views::test_support::{click_at, demo, press, shows, wait};

    #[gpui_kit::test]
    fn the_manager_installs_a_shared_pack_and_its_preview_opens(cx: &mut TestAppContext) {
        let (_backend, state, mut cx, _dir) = demo(cx);
        cx.update(|window, cx| open(state.clone(), window, cx));
        wait(&mut cx, "the manager's packs", &mut |cx| cx.read(|cx| state.read(cx).sticker_manager.is_some()));
        assert!(shows(&mut cx, "sticker-manager"));
        // The demo's packs are shared with us; Garden dots isn't installed.
        let garden = cx.read(|cx| state.read(cx).sticker_manager.clone().unwrap().received[1].clone());
        assert_eq!((garden.title.as_str(), garden.installed), ("Garden dots", false));
        press(&mut cx, "sticker-received-1-install");
        wait(&mut cx, "the install", &mut |cx| cx.read(|cx| state.read(cx).sticker_packs.len() == 2));

        // My Stickers lists both, in order.
        press(&mut cx, "sticker-tab-mine");
        let installed = cx.read(|cx| state.read(cx).sticker_manager.clone().unwrap().installed);
        assert_eq!(installed.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Demo shapes", "Garden dots"]);

        // Opening a pack (as a signal.art link or a row does) shows it.
        let link = signal_backend::stickers::pack_link(&garden.id, &garden.key);
        cx.update(|window, cx| {
            assert!(state.update(cx, |s, cx| s.open_signal_link(&link, cx)));
            open_preview(state.clone(), window, cx);
        });
        wait(&mut cx, "the preview", &mut |cx| shows(cx, "sticker-preview"));
        let Some(StickerPreview::Ready(preview)) = cx.read(|cx| state.read(cx).sticker_preview.clone()) else { panic!() };
        assert_eq!((preview.stickers.len(), preview.pack.installed), (4, true));
    }

    #[gpui_kit::test]
    fn a_shared_pack_hides_once_confirmed_and_installing_unhides_it(cx: &mut TestAppContext) {
        let (_backend, state, mut cx, _dir) = demo(cx);
        cx.update(|window, cx| open(state.clone(), window, cx));
        wait(&mut cx, "the manager's packs and config", &mut |cx| {
            cx.read(|cx| state.read(cx).sticker_manager.is_some() && state.read(cx).remote_config().sticker_pack_hiding())
        });
        let received = |cx: &mut VisualTestContext| -> Vec<StickerPackSummary> {
            cx.read(|cx| state.read(cx).sticker_manager.clone().unwrap().received)
        };
        let garden = received(&mut cx).into_iter().find(|p| p.title == "Garden dots").unwrap();
        assert!(!garden.installed);
        let lists = |cx: &mut VisualTestContext, id: &[u8]| received(cx).iter().any(|p| p.id == id);
        let hide = |cx: &mut VisualTestContext, pack: &StickerPackSummary| {
            let pack = pack.clone();
            cx.update(|window, cx| confirm_hide(state.clone(), pack, window, cx));
            press(cx, "ok");
        };

        // Hidden from "Shared With You" once confirmed; Undo brings it back.
        hide(&mut cx, &garden);
        wait(&mut cx, "the hide", &mut |cx| !lists(cx, &garden.id));
        state.read_with(&cx, |s, _| s.send(Command::UnhideStickerPack { id: garden.id.clone() }));
        wait(&mut cx, "the undo", &mut |cx| lists(cx, &garden.id));

        // Hidden again: listed under "Hidden sticker packs", once opened.
        assert!(!shows(&mut cx, "sticker-hidden-packs"), "nothing is hidden");
        hide(&mut cx, &garden);
        wait(&mut cx, "the second hide", &mut |cx| !lists(cx, &garden.id));
        let hidden = cx.read(|cx| state.read(cx).sticker_manager.clone().unwrap().hidden);
        assert_eq!(hidden.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Garden dots"]);
        use gpui_kit::test::TestWindowExt as _;
        let row = |cx: &mut VisualTestContext| cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find("sticker-hidden-0").is_some()
        });
        assert!(!row(&mut cx), "closed at first");
        press(&mut cx, "sticker-hidden-packs");
        assert!(row(&mut cx));

        // Then installed (as from a link): unhidden.
        state.read_with(&cx, |s, _| s.send(Command::InstallStickerPack { id: garden.id.clone(), key: garden.key.clone() }));
        wait(&mut cx, "the install", &mut |cx| received(cx).iter().any(|p| p.id == garden.id && p.installed));

        // Hiding an installed pack uninstalls it too, as Desktop's does.
        let installed = received(&mut cx).into_iter().find(|p| p.id == garden.id).unwrap();
        hide(&mut cx, &installed);
        wait(&mut cx, "the hide and uninstall", &mut |cx| {
            !lists(cx, &garden.id) && cx.read(|cx| !state.read(cx).sticker_packs.iter().any(|p| p.id == garden.id))
        });
    }

    #[gpui_kit::test]
    fn a_preview_sticker_opens_its_details_to_favorite_it(cx: &mut TestAppContext) {
        let (_backend, state, mut cx, _dir) = demo(cx);
        state.read_with(&cx, |s, _| {
            s.send(Command::LoadStickers);
            s.send(Command::LoadStickerManager);
        });
        wait(&mut cx, "the demo's packs and config", &mut |cx| {
            cx.read(|cx| {
                let s = state.read(cx);
                s.sticker_packs.len() == 1 && s.sticker_manager.is_some() && s.remote_config().sticker_favorites()
            })
        });
        let (shapes, garden) = cx.read(|cx| {
            let s = state.read(cx);
            let received = &s.sticker_manager.as_ref().unwrap().received;
            (s.sticker_packs[0].clone(), received.iter().find(|p| !p.installed).unwrap().clone())
        });

        // Demo shapes is installed: its first sticker can be favorited.
        // (Opened as a manager row does; the demo's pack ids are too short
        // for a link.)
        cx.update(|window, cx| {
            state.update(cx, |s, cx| s.open_sticker_pack(shapes.id.clone(), shapes.key.clone(), cx));
            open_preview(state.clone(), window, cx);
        });
        wait(&mut cx, "the preview", &mut |cx| shows(cx, "sticker-preview"));
        let Some(StickerPreview::Ready(preview)) = cx.read(|cx| state.read(cx).sticker_preview.clone()) else { panic!() };
        assert_eq!(preview.stickers[0].id, 0);
        assert!(!shows(&mut cx, "sticker-detail-0"));
        click_at(&mut cx, "sticker-preview-sticker-0");
        assert!(shows(&mut cx, "sticker-detail-0"));
        assert!(crate::views::test_support::painted_over_dialog(&mut cx, 296., 440.));
        press(&mut cx, "sticker-detail-favorite-0");
        wait(&mut cx, "the favorite", &mut |cx| {
            cx.read(|cx| state.read(cx).favorite_sticker_ids.contains(&(shapes.id.clone(), 0)))
        });
        // Favoriting closed the details; opened again, they offer removing it.
        assert!(!shows(&mut cx, "sticker-detail-0"));
        click_at(&mut cx, "sticker-preview-sticker-0");
        assert!(shows(&mut cx, "sticker-detail-0"));
        press(&mut cx, "sticker-detail-favorite-0");
        wait(&mut cx, "the unfavorite", &mut |cx| {
            cx.read(|cx| !state.read(cx).favorite_sticker_ids.contains(&(shapes.id.clone(), 0)))
        });

        // Garden dots isn't installed: its details offer nothing to do.
        cx.update(|window, cx| {
            window.close_all_dialogs(cx);
            state.update(cx, |s, cx| s.open_sticker_pack(garden.id.clone(), garden.key.clone(), cx));
            open_preview(state.clone(), window, cx);
        });
        wait(&mut cx, "the other preview", &mut |cx| {
            cx.read(|cx| matches!(&state.read(cx).sticker_preview, Some(StickerPreview::Ready(p)) if !p.pack.installed))
        });
        click_at(&mut cx, "sticker-preview-sticker-0");
        assert!(shows(&mut cx, "sticker-detail-0"));
        cx.update(|window, cx| {
            use gpui_kit::test::TestWindowExt as _;
            window.render_frame(cx);
            assert!(window.try_find("sticker-detail-favorite-0").is_none());
        });
    }
}
