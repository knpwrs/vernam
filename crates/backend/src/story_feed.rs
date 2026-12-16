//! Stories as the apps show them, after Desktop: who has stories up and in
//! what order (`getStories`), how long each shows (`getStoryDuration`),
//! the words under ours (`MyStories`), where one can be posted
//! (`SendStoryModal`), and the text story creator's choices
//! (`TextStoryCreator`). The GUI's stories views and the terminal app's
//! both follow these.

use std::collections::{HashMap, HashSet};

use signal_store::{AppDb, Conversation, ConversationId, ConversationKind, Story, StoryBackground, StoryFont, StorySendMode};

use crate::StoryList;

/// A person's or group's stories, for the list and the viewer.
#[derive(Debug, Clone, PartialEq)]
pub struct StoryGroup {
    pub chat: ConversationId,
    pub title: String,
    /// Oldest first.
    pub stories: Vec<Story>,
    pub hidden: bool,
}

impl StoryGroup {
    pub fn unread(&self) -> bool {
        self.stories.iter().any(|s| !s.read)
    }

    pub fn latest(&self) -> i64 {
        self.stories.last().map_or(0, |s| s.sent_at)
    }
}

/// The chat a story belongs to in the list: its group, else its author
/// (`None` for ours).
pub fn story_chat(story: &Story) -> Option<ConversationId> {
    story.group.clone().or_else(|| story.author.as_deref().map(ConversationId::direct))
}

/// The stories by who posted them (Desktop's `getStories`): one entry per
/// person or group, its stories oldest first; unviewed first, then newest.
/// Ours aren't included. `title_of` names a chat (`None`: unknown here;
/// a person's then takes the name the story came with).
pub fn story_groups(stories: &[Story], hidden: &HashSet<ConversationId>, title_of: impl Fn(&ConversationId) -> Option<String>) -> Vec<StoryGroup> {
    let mut groups: Vec<StoryGroup> = Vec::new();
    for story in stories.iter().filter(|s| s.author.is_some()) {
        let Some(chat) = story_chat(story) else { continue };
        match groups.iter_mut().find(|g| g.chat == chat) {
            Some(group) => group.stories.push(story.clone()),
            None => {
                let title = match &story.group {
                    Some(group) => title_of(group).unwrap_or_default(),
                    None => title_of(&chat).or_else(|| story.author_name.clone()).unwrap_or_default(),
                };
                groups.push(StoryGroup { hidden: hidden.contains(&chat), chat, title, stories: vec![story.clone()] });
            }
        }
    }
    for group in &mut groups {
        group.stories.sort_by_key(|s| s.sent_at);
    }
    groups.sort_by_key(|g| (!g.unread(), std::cmp::Reverse(g.latest())));
    groups
}

/// Our own stories still up, oldest first.
pub fn my_stories(stories: &[Story]) -> Vec<Story> {
    let mut mine: Vec<_> = stories.iter().filter(|s| s.author.is_none()).cloned().collect();
    mine.sort_by_key(|s| s.sent_at);
    mine
}

/// Desktop's Stories tab badge (`getStoriesNotificationCount`): chats with
/// an unviewed story, not hidden.
pub fn unread_story_chats(stories: &[Story], hidden: &HashSet<ConversationId>) -> usize {
    let mut chats = HashSet::new();
    for story in stories.iter().filter(|s| !s.read && s.author.is_some()) {
        if let Some(chat) = story_chat(story).filter(|c| !hidden.contains(c)) {
            chats.insert(chat);
        }
    }
    chats.len()
}

/// Desktop's `DEFAULT_DURATION`.
pub const DEFAULT_SECONDS: f64 = 5.;
/// Desktop's longest story (`MAX_VIDEO_DURATION`).
pub const MAX_SECONDS: f64 = 30.;
/// Desktop's caption, before "Read more" (`CAPTION_INITIAL_LENGTH`).
pub const CAPTION_LENGTH: usize = 200;
/// Quick reactions (Desktop's default reaction set).
pub const REACTIONS: [&str; 6] = ["❤️", "👍", "👎", "😂", "😮", "😢"];

/// Desktop's `getStoryDuration` for text: 5 seconds, a second more for
/// each 15 characters after the first 15, and 2 for a link.
pub fn text_seconds(text: &str, link: bool) -> f64 {
    let count = text.chars().count();
    let extra = count.saturating_sub(15).div_ceil(15);
    DEFAULT_SECONDS + extra as f64 + if link { 2. } else { 0. }
}

/// How long a photo shows: Desktop's default, or as long as its caption
/// takes to read.
pub fn photo_seconds(caption: &str) -> f64 {
    if caption.is_empty() { DEFAULT_SECONDS } else { text_seconds(caption, false) }
}

/// A video shows as long as it plays, up to Desktop's longest.
pub fn video_seconds(length: f64) -> f64 {
    length.min(MAX_SECONDS)
}

/// A caption cut to Desktop's length before "Read more".
pub fn short_caption(caption: &str) -> String {
    if caption.chars().count() > CAPTION_LENGTH {
        caption.chars().take(CAPTION_LENGTH).chain("…".chars()).collect()
    } else {
        caption.to_owned()
    }
}

/// Desktop's `MyStories__views`.
pub fn views_text(count: usize) -> String {
    if count == 1 { "1 view".into() } else { format!("{count} views") }
}

/// Desktop's `MyStories__replies`.
pub fn replies_text(count: usize) -> String {
    if count == 1 { "1 reply".into() } else { format!("{count} replies") }
}

/// The button under our story (Desktop's `StoryViewer`): its views, or
/// "Views off" with view receipts off, and its replies.
pub fn views_button_text(views: usize, replies: usize, receipts: bool) -> String {
    let mut parts = Vec::new();
    if receipts {
        parts.push(views_text(views));
    } else if replies == 0 {
        parts.push("Views off".to_owned());
    }
    if replies > 0 {
        parts.push(replies_text(replies));
    }
    parts.join(" ")
}

/// What the reply box says (Desktop's `StoryViewer`): "Reply to Group"
/// for a group's story, "Reply to {first name}" for a person's.
pub fn reply_placeholder(story: &Story, title: &str) -> String {
    match (&story.author, story.group.is_some()) {
        (None, _) => "Reply".to_owned(),
        (Some(_), true) => "Reply to Group".to_owned(),
        (Some(_), false) => format!("Reply to {}", title.split_whitespace().next().unwrap_or(title)),
    }
}

/// Desktop's "Reply to Group" button under a group's story.
pub fn group_replies_text(replies: usize) -> String {
    if replies == 0 { "Reply to Group".to_owned() } else { format!("Reply to Group · {}", replies_text(replies)) }
}

/// What a reply to a group story reads as in its replies.
pub fn reply_body(reply: &signal_store::StoryReply) -> String {
    match &reply.emoji {
        _ if reply.deleted => "This message was deleted.".to_owned(),
        Some(emoji) => format!("Reacted to the story {emoji}"),
        None => reply.body.clone(),
    }
}

/// Desktop's words with view receipts off, in place of who viewed.
pub const VIEWS_OFF_TEXT: &str =
    "Enable view receipts to see who’s viewed your stories. Open the Signal app on your mobile device and navigate to Settings > Stories.";
/// Desktop's, to a group story's former member.
pub const NOT_A_MEMBER_TEXT: &str = "You can\u{2019}t reply to this story because you\u{2019}re no longer a member of this group.";
/// Desktop's confirmation before deleting one of our stories.
pub const DELETE_STORY_TEXT: &str = "Delete this story? It will also be deleted for everyone who received it.";
/// Desktop's confirmation before taking a group's story off the list.
pub const REMOVE_GROUP_STORY_TEXT: &str =
    "Remove story? This will remove the story from your list, but you will still be able to view stories from this group.";

/// The stories' settings, as the apps keep them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StorySettings {
    /// Chats (people or groups) whose stories are hidden.
    pub hidden: HashSet<ConversationId>,
    /// Stories are turned off.
    pub disabled: bool,
    /// Story view receipts, if set (unset follows read receipts).
    pub view_receipts: Option<bool>,
    pub read_receipts: bool,
    /// My Story's privacy and the custom stories.
    pub lists: Vec<StoryList>,
    /// My Story's viewers were chosen (Desktop's `hasSetMyStoriesPrivacy`).
    pub my_story_privacy_set: bool,
    /// Groups' story send modes that aren't the default.
    pub send_modes: HashMap<ConversationId, StorySendMode>,
}

impl StorySettings {
    /// Reads them from the store.
    pub async fn load(db: &AppDb) -> signal_store::Result<Self> {
        let hidden = db.setting(crate::SETTING_HIDDEN_STORIES).await?;
        let disabled = db.setting(crate::SETTING_STORIES_DISABLED).await?;
        let view_receipts = db.setting(crate::SETTING_STORY_VIEW_RECEIPTS).await?;
        let read_receipts = db.setting(crate::SETTING_READ_RECEIPTS).await?;
        let lists = db.setting(crate::SETTING_STORY_LISTS).await?;
        let privacy_set = db.setting(crate::SETTING_MY_STORY_PRIVACY_SET).await?;
        let send_modes = db.story_send_modes().await?;
        Ok(Self {
            hidden: hidden
                .and_then(|h| serde_json::from_str::<Vec<String>>(&h).ok())
                .unwrap_or_default()
                .into_iter()
                .map(ConversationId)
                .collect(),
            disabled: disabled.as_deref() == Some("true"),
            view_receipts: view_receipts.map(|v| v != "false"),
            read_receipts: crate::setting_on(read_receipts.as_deref()),
            lists: lists.and_then(|l| serde_json::from_str(&l).ok()).unwrap_or_default(),
            my_story_privacy_set: privacy_set.as_deref() == Some("true"),
            send_modes: send_modes.into_iter().collect(),
        })
    }

    /// Story view receipts are on: as set, else as read receipts are
    /// (Desktop's `areStoryViewReceiptsEnabled`).
    pub fn view_receipts_on(&self) -> bool {
        self.view_receipts.unwrap_or(self.read_receipts)
    }

    /// My Story's privacy, or as Desktop starts it.
    pub fn my_story(&self) -> StoryList {
        self.lists.iter().find(|l| l.is_my_story()).cloned().unwrap_or_else(StoryList::my_story)
    }

    /// The custom stories, in Storage Service's order.
    pub fn custom_lists(&self) -> Vec<StoryList> {
        self.lists.iter().filter(|l| !l.is_my_story()).cloned().collect()
    }

    /// A group's story send mode (Desktop's `getStorySendMode`).
    pub fn send_mode(&self, group: &ConversationId) -> StorySendMode {
        self.send_modes.get(group).copied().unwrap_or_default()
    }
}

/// Desktop's `isGroupInStoryMode`: a group we're in whose story is on the
/// list, always or (by default) while it has stories up.
pub fn group_in_story_mode(group: &Conversation, mode: StorySendMode, stories: &[Story]) -> bool {
    if group.kind != ConversationKind::Group || group.left || group.ended {
        return false;
    }
    match mode {
        StorySendMode::Always => true,
        StorySendMode::Never => false,
        StorySendMode::IfActive => stories.iter().any(|s| s.group.as_ref() == Some(&group.id)),
    }
}

/// The group stories we can post to (Desktop's `getGroupStories`), by
/// title, among `chats`.
pub fn group_stories<'a>(chats: impl IntoIterator<Item = &'a Conversation>, settings: &StorySettings, stories: &[Story]) -> Vec<Conversation> {
    let mut groups: Vec<Conversation> =
        chats.into_iter().filter(|c| group_in_story_mode(c, settings.send_mode(&c.id), stories)).cloned().collect();
    groups.sort_by_key(|g| g.title.to_lowercase());
    groups
}

/// Desktop's `StoriesSettings__viewers`.
pub fn viewers_text(count: usize) -> String {
    if count == 1 { "1 viewer".into() } else { format!("{count} viewers") }
}

/// What My Story says it goes to (Desktop's `SendStoryModal`).
pub fn my_story_detail(my_story: &StoryList, privacy_set: bool) -> String {
    if !privacy_set {
        "Choose who can view your story".to_owned()
    } else if my_story.block_list && !my_story.members.is_empty() {
        format!("All Signal connections · {} excluded", my_story.members.len())
    } else if my_story.members.is_empty() || my_story.block_list {
        "All Signal connections".to_owned()
    } else {
        format!("Only share with · {}", viewers_text(my_story.members.len()))
    }
}

/// A custom story's line in the send list.
pub fn custom_story_detail(list: &StoryList) -> String {
    format!("Custom story · {}", viewers_text(list.members.len()))
}

/// A group story's line in the send list.
pub fn group_story_detail(members: usize) -> String {
    format!("Group story · {}", viewers_text(members))
}

/// Desktop's text story backgrounds, BG1 to BG8 (`TextStoryCreator`).
pub fn text_backgrounds() -> Vec<StoryBackground> {
    let gradient = |colors: [u32; 4]| StoryBackground::Gradient { colors: colors.to_vec(), positions: vec![0., 0.33, 0.66, 1.], angle: 180 };
    vec![
        StoryBackground::Color(4285041620),
        StoryBackground::Color(4287006657),
        StoryBackground::Color(4290019212),
        StoryBackground::Color(4287205768),
        StoryBackground::Color(4283667331),
        gradient([0xff19a9fa, 0xff7097d7, 0xffd1998d, 0xffffc369]),
        gradient([0xff4437d8, 0xff6b70de, 0xffb774e0, 0xffff8e8e]),
        gradient([0xff004044, 0xff2c5f45, 0xff648e52, 0xff93b864]),
    ]
}

/// Desktop's style choices, in its order.
pub const TEXT_FONTS: [(StoryFont, &str); 5] = [
    (StoryFont::Regular, "Regular"),
    (StoryFont::Bold, "Bold"),
    (StoryFont::Serif, "Serif"),
    (StoryFont::Script, "Script"),
    (StoryFont::Condensed, "Condensed"),
];

/// Desktop's `COLOR_WHITE_INT`: a text story's text, with the color
/// slider where it starts.
pub const TEXT_WHITE: u32 = 0xffff_ffff;

/// A background's color at `t` along it (0 at its start, 1 at its end),
/// as ARGB: a gradient's stops blended.
pub fn background_at(background: &StoryBackground, t: f32) -> u32 {
    match background {
        StoryBackground::Color(color) => *color,
        StoryBackground::Gradient { colors, positions, .. } => {
            let Some(&first) = colors.first() else { return TEXT_WHITE };
            let stop = |ix: usize| positions.get(ix).copied().unwrap_or(ix as f32 / (colors.len().max(2) - 1) as f32);
            let t = t.clamp(0., 1.);
            for ix in 1..colors.len() {
                let (start, end) = (stop(ix - 1), stop(ix));
                if t <= end {
                    let along = if end > start { (t - start) / (end - start) } else { 1. };
                    return blend(colors[ix - 1], colors[ix], along.clamp(0., 1.));
                }
            }
            colors.last().copied().unwrap_or(first)
        }
    }
}

fn blend(from: u32, to: u32, t: f32) -> u32 {
    let channel = |shift: u32| {
        let (a, b) = (((from >> shift) & 0xff) as f32, ((to >> shift) & 0xff) as f32);
        ((a + (b - a) * t).round() as u32) << shift
    };
    channel(24) | channel(16) | channel(8) | channel(0)
}

/// Desktop's longest story video (`isVideoGoodForStories`: 30.999 s).
pub const MAX_VIDEO_SECONDS: f64 = 30.999;

/// The boxes in `data`: `(type, contents)`, as MP4 lays them out (a 32-bit
/// size, or 1 and a 64-bit one, or 0 for "to the end").
fn mp4_boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let header = data.get(at..at + 8)?;
        let kind = &header[4..8];
        let size32 = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        let (start, size) = match size32 {
            0 => (at + 8, data.len() - at),
            1 => (at + 16, usize::try_from(u64::from_be_bytes(data.get(at + 8..at + 16)?.try_into().ok()?)).ok()?),
            size => (at + 8, size),
        };
        let end = at.checked_add(size)?;
        if size < start - at || end > data.len() {
            return None;
        }
        let contents = &data[start..end];
        at = end;
        Some((kind, contents))
    })
}

/// An MP4's length in seconds, from its movie header (`moov` → `mvhd`), as
/// Desktop reads it before posting a video.
pub fn mp4_seconds(bytes: &[u8]) -> Option<f64> {
    let (_, moov) = mp4_boxes(bytes).find(|(kind, _)| *kind == b"moov")?;
    let (_, mvhd) = mp4_boxes(moov).find(|(kind, _)| *kind == b"mvhd")?;
    let version = *mvhd.first()?;
    let read = |from: usize, len: usize| -> Option<u64> { Some(mvhd.get(from..from + len)?.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b))) };
    let (timescale, duration) = if version == 1 { (read(20, 4)?, read(24, 8)?) } else { (read(12, 4)?, read(16, 4)?) };
    (timescale > 0).then(|| duration as f64 / timescale as f64)
}

/// What a picked file goes as: a photo by its signature, as the composer
/// decides what goes the photo way (`content_type_for_file` knows no
/// picture formats), else by its name (an MP4 video).
pub fn story_file_type(name: &str, bytes: &[u8]) -> String {
    match crate::media::ImageKind::sniff(bytes) {
        Some(kind) => kind.content_type().to_owned(),
        None => crate::media::content_type_for_file(name).to_owned(),
    }
}

/// Why a picked file can't be a story (Desktop's words), if it can't.
pub fn story_file_problem(bytes: &[u8], content_type: &str) -> Option<&'static str> {
    if !content_type.starts_with("image/") && !content_type.starts_with("video/") {
        return Some("A story can be a photo or a video.");
    }
    if content_type.starts_with("image/") {
        return None;
    }
    if content_type != "video/mp4" {
        return Some("Cannot post video to story as it is an unsupported file format");
    }
    match mp4_seconds(bytes) {
        Some(seconds) if seconds <= MAX_VIDEO_SECONDS => None,
        Some(_) => Some("Cannot post video to story as it is too long"),
        None => Some("Cannot post video to story as it is an unsupported file format"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use signal_store::{StoryContent, TextStory};

    fn story(id: i64, author: Option<&str>, group: Option<&str>, sent_at: i64, read: bool) -> Story {
        Story {
            id,
            author: author.map(Into::into),
            author_name: author.map(|a| format!("Name {a}")),
            sent_at,
            received_at: sent_at,
            group: group.map(|g| ConversationId(g.into())),
            content: StoryContent::Text(TextStory::default()),
            allows_replies: true,
            read,
            expires_at: sent_at + signal_store::STORY_LIFETIME_MS,
            replies: Vec::new(),
            views: Vec::new(),
            recipients: Vec::new(),
        }
    }

    #[test]
    fn stories_group_by_who_posted_them_unviewed_first() {
        let stories = [
            story(1, Some("a"), None, 10, true),
            story(2, Some("b"), None, 5, false),
            story(3, Some("a"), None, 20, true),
            story(4, Some("c"), Some("g"), 30, true),
            story(5, None, None, 40, true),
        ];
        let hidden: HashSet<_> = [ConversationId("g".into())].into();
        let groups = story_groups(&stories, &hidden, |chat| (chat.0 == "g").then(|| "Group".to_owned()));
        let order: Vec<_> = groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(order, ["Name b", "Group", "Name a"], "unviewed first, then newest");
        assert!(groups[1].hidden);
        assert_eq!(groups[2].stories.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 3], "oldest first");
        assert_eq!(my_stories(&stories).len(), 1);
        assert_eq!(unread_story_chats(&stories, &hidden), 1);
    }

    #[test]
    fn text_stories_show_for_desktops_time() {
        assert_eq!(text_seconds("short", false), 5.);
        assert_eq!(text_seconds(&"x".repeat(16), false), 6.);
        assert_eq!(text_seconds(&"x".repeat(45), false), 7.);
        assert_eq!(text_seconds("short", true), 7., "a link adds two");
        assert_eq!(video_seconds(45.), MAX_SECONDS);
    }

    #[test]
    fn our_stories_say_views_and_replies_as_desktop_does() {
        assert_eq!(views_button_text(0, 0, true), "0 views");
        assert_eq!(views_button_text(1, 1, true), "1 view 1 reply");
        assert_eq!(views_button_text(3, 0, false), "Views off");
        assert_eq!(views_button_text(3, 2, false), "2 replies", "replies take the place of Views off");
    }

    #[test]
    fn picked_files_go_as_photos_by_their_signature_and_videos_by_name() {
        let png = [0x89, b'P', b'N', b'G', 0, 0];
        assert_eq!(story_file_type("ridge.png", &png), "image/png");
        assert_eq!(story_file_type("ridge", &png), "image/png");
        assert_eq!(story_file_type("clip.mp4", b"...."), "video/mp4");
        assert_eq!(story_file_problem(b"notes", &story_file_type("notes.txt", b"notes")), Some("A story can be a photo or a video."));
        assert_eq!(story_file_problem(&png, "image/png"), None);
    }

    #[test]
    fn gradients_blend_between_their_stops() {
        let gradient = StoryBackground::Gradient { colors: vec![0xff000000, 0xffffffff], positions: vec![0., 1.], angle: 180 };
        assert_eq!(background_at(&gradient, 0.), 0xff000000);
        assert_eq!(background_at(&gradient, 1.), 0xffffffff);
        assert_eq!(background_at(&gradient, 0.5), 0xff808080);
        assert_eq!(background_at(&StoryBackground::Color(0xff123456), 0.3), 0xff123456);
    }
}
