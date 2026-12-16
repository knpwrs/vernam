//! Sticker packs as Signal Desktop's sticker manager shows them
//! (`ts/components/stickers/StickerManager.dom.tsx`,
//! `ts/state/selectors/stickers.std.ts`): installed, the Signal Artist
//! Series, and the packs of stickers we received; and the `signal.art`
//! links that name a pack (`ts/types/Stickers.preload.ts`'s
//! `getDataFromLink`).

use std::path::PathBuf;

use base64::Engine as _;

/// Desktop's `BLESSED_PACKS` (`ts/types/Stickers.preload.ts`): the Signal
/// Artist Series, as hex id and base64 key, in Desktop's order.
const BLESSED_PACKS: [(&str, &str); 11] = [
    ("42fb75e1827c0c945cfb5ca0975db03c", "7uJ+K593PgpV6iTDQLe+hYcRpuK9m27nBEND4OQovmU="),
    ("ccc89a05dc077856b57351e90697976c", "RXMOYPCdVWYRUiN0RTemt9nqmc7qy3eh+9aAG5YH+88="),
    ("fb535407d2f6497ec074df8b9c51dd1d", "F+lxwTQDViJ4HS7iSeZHO3dFg3ULaMEbuCt1CcaLbf0="),
    ("3044281a51307306e5442f2e9070953a", "xMqqhDl+GmMKWWD1SguCdTyIpeUuDe/mFbpN2A8TDL8="),
    ("a2414255948558316f37c1d36c64cd28", "/aEpNxltI28cqeEZalZULh0c72/4TivgOChxf6IK02Y="),
    ("684d2b7bcfc2eec6f57f2e7be0078e0f", "hm4Ny0obJfKwTfJwzXQnI+SmVVwKGrw/PzDcxaIBDFU="),
    ("f19548e5afa38d1ce4f5c3191eba5e30", "LLMHZ0D2aapExsBjKQskmn0ApLAu2PnppbkCo38bvEE="),
    ("9acc9e8aba563d26a4994e69263e3b25", "Wm3/OUjCjvubeq+T7MN1xp/DFueAd+0mhnoU0QoPahI="),
    ("e61fa0867031597467ccc036cc65d403", "E657GnQHMYKA6bOMEmHe044OcTi5+WSmzLtz5A9zeps="),
    ("cca32f5b905208b7d0f1e17f23fdc185", "i/jpX3pFver+DI9bAC7wGrlbjxtbqsQBnM1ra+Cxg3o="),
    ("cfc50156556893ef9838069d3890fe49", "X1vqt9OCRDywCh5I65Upe2uMrf0GMeXQ2dyUnmmZ/0s="),
];

/// The Signal Artist Series packs: `(id, key)`.
pub fn blessed_packs() -> Vec<(Vec<u8>, Vec<u8>)> {
    BLESSED_PACKS
        .iter()
        .filter_map(|(id, key)| Some((hex::decode(id).ok()?, base64::engine::general_purpose::STANDARD.decode(key).ok()?)))
        .collect()
}

pub fn is_blessed(id: &[u8]) -> bool {
    BLESSED_PACKS.iter().any(|(blessed, _)| hex::decode(blessed).is_ok_and(|b| b == id))
}

/// A pack's `signal.art` link (Desktop's `artAddStickersRoute.toWebUrl`).
pub fn pack_link(id: &[u8], key: &[u8]) -> String {
    crate::sticker_upload::share_url(id, key)
}

/// The pack a sticker link names (`signal.art/addstickers` or
/// `sgnl://addstickers`, read by [`crate::routes`]), checked as Desktop's
/// `getDataFromLink` and `isPackIdValid` check it: a 16-byte id and a
/// 32-byte key, in hex.
pub fn parse_pack_link(link: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    match crate::routes::parse(link)? {
        crate::routes::Route::AddStickers { pack_id, pack_key } => pack_of(&pack_id, &pack_key),
        _ => None,
    }
}

/// A route's hex pack id and key, when they're a pack's.
pub fn pack_of(pack_id: &str, pack_key: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let id = hex::decode(pack_id).ok().filter(|i| i.len() == 16)?;
    let key = hex::decode(pack_key).ok().filter(|k| k.len() == 32)?;
    Some((id, key))
}

/// Whether a link is a sticker pack's (Desktop's `isStickerPack`): its
/// preview shows the pack's cover small, and opens the pack.
pub fn is_sticker_pack_link(link: &str) -> bool {
    parse_pack_link(link).is_some()
}

/// One pack as the sticker manager lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct StickerPackSummary {
    pub id: Vec<u8>,
    pub key: Vec<u8>,
    /// Empty until its manifest is fetched.
    pub title: String,
    pub author: String,
    pub cover: Option<PathBuf>,
    pub sticker_count: u32,
    pub installed: bool,
    pub blessed: bool,
}

/// What Desktop's sticker manager lists: "My Stickers" in order, the
/// Signal Artist Series, and "Shared With You" (received packs, installed
/// ones too, newest first).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StickerManagerView {
    pub installed: Vec<StickerPackSummary>,
    pub blessed: Vec<StickerPackSummary>,
    pub received: Vec<StickerPackSummary>,
    /// Packs hidden from `received` (Desktop's `getHiddenStickerPacks`).
    pub hidden: Vec<StickerPackSummary>,
}

/// A pack opened in Desktop's `StickerPreviewModal`, its stickers
/// downloaded (for one not installed, into a cache).
#[derive(Debug, Clone, PartialEq)]
pub struct StickerPackPreview {
    pub pack: StickerPackSummary,
    pub stickers: Vec<crate::StickerView>,
}

/// Where the stickers sent last are kept, newest first: the sticker
/// picker's "Recently used" (Desktop's `recentStickers`).
pub const RECENT_STICKERS_SETTING: &str = "stickers.recent";
/// Desktop keeps a row or so of recent stickers.
pub const MAX_RECENT_STICKERS: usize = 8;

/// `hex(pack):id,hex(pack):id`.
pub fn format_recent_stickers(recents: &[(Vec<u8>, u32)]) -> String {
    recents
        .iter()
        .map(|(pack, id)| format!("{}:{id}", pack.iter().map(|b| format!("{b:02x}")).collect::<String>()))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn parse_recent_stickers(value: &str) -> Vec<(Vec<u8>, u32)> {
    value
        .split(',')
        .filter_map(|item| {
            let (pack, id) = item.split_once(':')?;
            let pack = (0..pack.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(pack.get(i..i + 2)?, 16).ok())
                .collect::<Option<Vec<u8>>>()?;
            Some((pack, id.parse().ok()?))
        })
        .collect()
}

/// A sticker just sent goes first among the recents, once.
pub fn note_recent_sticker(recents: &mut Vec<(Vec<u8>, u32)>, pack_id: &[u8], sticker_id: u32) {
    recents.retain(|(pack, id)| !(pack == pack_id && *id == sticker_id));
    recents.insert(0, (pack_id.to_owned(), sticker_id));
    recents.truncate(MAX_RECENT_STICKERS);
}

/// A titled run of the sticker picker's stickers, each with the pack it
/// sends with.
pub type PickerSection = (String, Vec<(std::sync::Arc<crate::StickerPackView>, crate::StickerView)>);

/// The sticker picker without a search, as Desktop's `FunPanelStickers`
/// lists it: favorites (`favorites` is `None` without the
/// `stickerFavorites` flag), recently used, then each installed pack in
/// order. A favorite from a pack that isn't installed sends with a pack of
/// its own; a recent from one that isn't is left out.
pub fn picker_sections(
    packs: &[std::sync::Arc<crate::StickerPackView>],
    favorites: Option<&[crate::FavoriteStickerView]>,
    recents: &[(Vec<u8>, u32)],
) -> Vec<PickerSection> {
    use std::sync::Arc;
    let mut sections = Vec::new();
    if let Some(favorites) = favorites {
        let favorites: Vec<_> = favorites
            .iter()
            .map(|f| {
                let pack = packs.iter().find(|p| p.id == f.pack_id).cloned().unwrap_or_else(|| {
                    Arc::new(crate::StickerPackView {
                        id: f.pack_id.clone(),
                        key: f.pack_key.clone(),
                        title: String::new(),
                        author: String::new(),
                        stickers: vec![f.sticker.clone()],
                    })
                });
                (pack, f.sticker.clone())
            })
            .collect();
        if !favorites.is_empty() {
            sections.push(("Favorites".to_owned(), favorites));
        }
    }
    let recents: Vec<_> = recents
        .iter()
        .filter_map(|(pack_id, id)| {
            let pack = packs.iter().find(|p| p.id == *pack_id)?;
            let sticker = pack.stickers.iter().find(|s| s.id == *id)?;
            Some((pack.clone(), sticker.clone()))
        })
        .collect();
    if !recents.is_empty() {
        sections.push(("Recently used".to_owned(), recents));
    }
    for pack in packs {
        let stickers = pack.stickers.iter().map(|s| (pack.clone(), s.clone())).collect();
        sections.push((pack.title.clone(), stickers));
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_stickers_round_trip() {
        let recents = vec![(vec![0xde, 0x70], 3), (vec![0x01], 12)];
        assert_eq!(parse_recent_stickers(&format_recent_stickers(&recents)), recents);
        assert_eq!(parse_recent_stickers("junk,zz:1,ab:x"), vec![]);
        let mut recents = recents;
        note_recent_sticker(&mut recents, &[0x01], 12);
        assert_eq!(recents, vec![(vec![0x01], 12), (vec![0xde, 0x70], 3)], "once, first");
        for id in 0..20 {
            note_recent_sticker(&mut recents, &[0x02], id);
        }
        assert_eq!((recents.len(), recents[0].1), (MAX_RECENT_STICKERS, 19));
    }

    #[test]
    fn the_picker_lists_favorites_recents_then_packs() {
        use std::sync::Arc;
        let sticker = |id| crate::StickerView { id, emoji: None, path: format!("{id}.webp").into() };
        let pack = Arc::new(crate::StickerPackView { id: vec![1], key: vec![2], title: "Pack".into(), author: String::new(), stickers: vec![sticker(0), sticker(1)] });
        let elsewhere = crate::FavoriteStickerView { pack_id: vec![9], pack_key: vec![8], sticker: sticker(5) };
        let titles = |sections: &[PickerSection]| sections.iter().map(|(t, s)| (t.clone(), s.len())).collect::<Vec<_>>();
        let packs = [pack.clone()];
        let sections = picker_sections(&packs, Some(std::slice::from_ref(&elsewhere)), &[(vec![1], 1), (vec![7], 0)]);
        assert_eq!(titles(&sections), [("Favorites".into(), 1), ("Recently used".into(), 1), ("Pack".into(), 2)]);
        assert_eq!(sections[0].1[0].0.id, vec![9], "a pack of its own");
        let sections = picker_sections(&packs, None, &[]);
        assert_eq!(titles(&sections), [("Pack".into(), 2)], "favorites off, nothing recent");
    }

    #[test]
    fn links_name_packs_as_desktops_do() {
        let (id, key) = (vec![0xab; 16], vec![0xcd; 32]);
        let link = pack_link(&id, &key);
        assert_eq!(parse_pack_link(&link), Some((id.clone(), key.clone())));
        assert!(is_sticker_pack_link("https://signal.art/addstickers#pack_id=abababababababababababababababab&pack_key=cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"));
        assert_eq!(parse_pack_link(&link.replace("https://signal.art/addstickers/#", "sgnl://addstickers?")), Some((id.clone(), key.clone())));
        // Another host, a short id, or no key.
        assert_eq!(parse_pack_link(&link.replace("signal.art", "signal.org")), None);
        assert_eq!(parse_pack_link("https://signal.art/addstickers/#pack_id=abab&pack_key=cd"), None);
        assert_eq!(parse_pack_link("https://signal.art/addstickers/#pack_id=abababababababababababababababab"), None);
    }

    #[test]
    fn the_artist_series_is_desktops() {
        let packs = blessed_packs();
        assert_eq!(packs.len(), 11);
        assert!(packs.iter().all(|(id, key)| id.len() == 16 && key.len() == 32));
        assert!(is_blessed(&packs[0].0) && !is_blessed(&[0; 16]));
    }
}

/// Every favorite sticker by (pack id, sticker id), image or not
/// ([`crate::Event::FavoriteStickerIds`]).
pub(crate) async fn favorite_sticker_ids(db: &signal_store::AppDb) -> signal_store::Result<Vec<(Vec<u8>, u32)>> {
    Ok(db
        .favorite_stickers()
        .await?
        .into_iter()
        .filter(signal_store::FavoriteSticker::is_active)
        .filter_map(|f| Some((hex::decode(&f.pack_id).ok()?, f.sticker_id)))
        .collect())
}
