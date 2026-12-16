//! `/profile`: our profile as the GUI's profile editor
//! (`views::profile_editor`, after Desktop's `ProfileEditor`) edits it,
//! a page at a time over the chat: the name, the about and its emoji, the
//! username (reserved as it's typed, then confirmed), and its link. The
//! limits, questions and errors are the GUI's (`signal_backend::profiles`
//! and `signal_backend::usernames`). The photo isn't here: a terminal
//! can't crop one. The about's emoji is typed (or its `:shortcode`), as
//! there's no emoji picker; the link shows as text and a QR code, for
//! copying from the terminal, as there's no clipboard button.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use signal_backend::profiles::{ABOUT_BYTES, ABOUT_GRAPHEMES, AvatarChange, DEFAULT_BIOS, NAME_BYTES, NAME_GRAPHEMES, ProfileEdit};
use signal_backend::usernames::{self, DISCRIMINATOR_MAX_LENGTH, Reservation, UsernameProblem};
use signal_backend::{Command, Event, OwnProfile};
use signal_store::truncate_text;

use super::{App, Msg, NOTICE_SHOWN};
use crate::input::Input;

/// The GUI waits this long after typing before reserving (Desktop's
/// `INPUT_DELAY_MS`).
const RESERVE_DELAY: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Main,
    Name,
    About,
    Username,
    Link,
}

impl Page {
    /// Desktop's titles (`ProfileEditorModal--*`).
    pub fn title(self) -> &'static str {
        match self {
            Page::Main => "Profile",
            Page::Name => "Your Name",
            Page::About => "About",
            Page::Username => "Username",
            Page::Link => "Sharing",
        }
    }
}

/// A row of a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Name,
    About,
    Username,
    Link,
    DeleteUsername,
    Given,
    Family,
    Emoji,
    AboutText,
    /// One of Desktop's preset abouts.
    Preset(usize),
    Nickname,
    Digits,
    ResetLink,
}

/// A question asked, which Enter again answers yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    ReplaceUsername,
    DeleteUsername(String),
    ResetLink,
}

impl Ask {
    /// The GUI's words.
    pub fn text(&self) -> String {
        match self {
            Ask::ReplaceUsername => "Changing your username will reset your existing QR code and link. Are you sure?".into(),
            Ask::DeleteUsername(username) => format!(
                "This will remove your username and disable your QR code and link. “{username}” will be available for others to claim. Are you sure?"
            ),
            Ask::ResetLink => "If you reset your QR code and link, your existing QR code and link will no longer work.".into(),
        }
    }
}

/// The username page's state (the GUI's `UsernameState`, Desktop's
/// `usernameReservation`).
#[derive(Debug, Default)]
pub struct UsernameState {
    pub reservation: Option<Reservation>,
    pub problem: Option<UsernameProblem>,
    pub reserving: bool,
    pub confirming: bool,
    /// The digits were typed (Desktop's `customDiscriminator`).
    custom_digits: bool,
    /// What the last reservation asked for, to match its answer.
    asked: Option<(String, Option<String>)>,
    /// When to reserve what's typed.
    due: Option<(Instant, String, Option<String>)>,
}

#[derive(Debug)]
pub struct ProfileView {
    pub page: Page,
    /// Ours, once read.
    pub profile: Option<OwnProfile>,
    pub cursor: usize,
    pub given: Input,
    pub family: Input,
    pub about: Input,
    /// The about's emoji as typed: an emoji or its shortcode.
    pub emoji: Input,
    pub nickname: Input,
    pub digits: Input,
    pub username: UsernameState,
    /// Waiting for a profile write's answer.
    pub saving: bool,
    pub resetting_link: bool,
    pub asked: Option<(Ask, Instant)>,
    /// Why the last save didn't, or what failed.
    pub error: Option<String>,
}

impl ProfileView {
    fn new() -> Self {
        Self {
            page: Page::Main,
            profile: None,
            cursor: 0,
            given: Input::default(),
            family: Input::default(),
            about: Input::default(),
            emoji: Input::default(),
            nickname: Input::default(),
            digits: Input::default(),
            username: UsernameState::default(),
            saving: false,
            resetting_link: false,
            asked: None,
            error: None,
        }
    }

    /// The page's rows in order.
    pub fn rows(&self) -> Vec<Row> {
        match self.page {
            Page::Main => {
                let mut rows = vec![Row::Name, Row::About, Row::Username];
                if self.profile.as_ref().is_some_and(|p| p.username.is_some()) {
                    rows.extend([Row::Link, Row::DeleteUsername]);
                }
                rows
            }
            Page::Name => vec![Row::Given, Row::Family],
            Page::About => {
                let mut rows = vec![Row::Emoji, Row::AboutText];
                rows.extend((0..DEFAULT_BIOS.len()).map(Row::Preset));
                rows
            }
            Page::Username => vec![Row::Nickname, Row::Digits],
            Page::Link => vec![Row::ResetLink],
        }
    }

    pub fn row(&self) -> Row {
        let rows = self.rows();
        rows[self.cursor.min(rows.len() - 1)]
    }

    /// The field a row edits.
    pub fn field(&mut self, row: Row) -> Option<&mut Input> {
        Some(match row {
            Row::Given => &mut self.given,
            Row::Family => &mut self.family,
            Row::Emoji => &mut self.emoji,
            Row::AboutText => &mut self.about,
            Row::Nickname => &mut self.nickname,
            Row::Digits => &mut self.digits,
            _ => return None,
        })
    }

    /// Opens a page, filled with what we have (the GUI's `go`).
    fn go(&mut self, page: Page) {
        let profile = self.profile.clone().unwrap_or_default();
        match page {
            Page::Name => {
                self.given.set(&profile.given_name);
                self.family.set(&profile.family_name);
            }
            Page::About => {
                self.about.set(&profile.about);
                self.emoji.set(&profile.about_emoji);
            }
            Page::Username => {
                let current = profile.username.clone().unwrap_or_default();
                self.nickname.set(usernames::nickname_of(&current));
                self.digits.set(usernames::discriminator_of(&current).unwrap_or_default());
                self.username = UsernameState::default();
            }
            Page::Main | Page::Link => {}
        }
        // Back on the main page, the row of the page left.
        self.cursor = match (page, self.page) {
            (Page::Main, Page::About) => 1,
            (Page::Main, Page::Username) => 2,
            (Page::Main, Page::Link) => 3,
            _ => 0,
        };
        self.page = page;
        self.asked = None;
        self.error = None;
    }

    /// After `row`'s field changed: kept within its limits, and a
    /// username reserved anew.
    fn after_edit(&mut self, row: Row) {
        self.error = None;
        match row {
            Row::Given => limit(&mut self.given, NAME_GRAPHEMES, NAME_BYTES),
            Row::Family => limit(&mut self.family, NAME_GRAPHEMES, NAME_BYTES),
            Row::AboutText => limit(&mut self.about, ABOUT_GRAPHEMES, ABOUT_BYTES),
            Row::Nickname => nickname_changed(self),
            Row::Digits => digits_changed(self),
            _ => {}
        }
    }

    /// What the name page would save: a first name, and something new
    /// (Desktop's `shouldDisableSave`); `Err` says why not.
    fn name_edit(&self) -> Result<Option<ProfileEdit>, &'static str> {
        let Some(mut edit) = self.edit() else { return Ok(None) };
        let given = self.given.text().trim().to_owned();
        let family = self.family.text().trim().to_owned();
        if given.is_empty() {
            return Err("First Name (Required)");
        }
        if given == edit.given_name && family == edit.family_name {
            return Ok(None);
        }
        edit.given_name = given;
        edit.family_name = family;
        Ok(Some(edit))
    }

    /// What the about page would save; `Err` when the emoji isn't one.
    fn about_edit(&self) -> Result<Option<ProfileEdit>, &'static str> {
        let Some(mut edit) = self.edit() else { return Ok(None) };
        let about = self.about.text().to_owned();
        // What's there already stays, whatever made it.
        let typed = self.emoji.text().trim();
        let emoji = if typed == edit.about_emoji { Some(edit.about_emoji.clone()) } else { about_emoji(typed) };
        let Some(emoji) = emoji else { return Err("Type an emoji, or its :shortcode") };
        // An empty about has no emoji (Desktop clears it with the text).
        let emoji = if about.is_empty() { String::new() } else { emoji };
        if about == edit.about && emoji == edit.about_emoji {
            return Ok(None);
        }
        edit.about = about;
        edit.about_emoji = emoji;
        Ok(Some(edit))
    }

    /// Our profile as it is, the photo kept.
    fn edit(&self) -> Option<ProfileEdit> {
        let profile = self.profile.clone()?;
        Some(ProfileEdit {
            given_name: profile.given_name,
            family_name: profile.family_name,
            about: profile.about,
            about_emoji: profile.about_emoji,
            avatar: AvatarChange::Keep,
        })
    }
}

/// The emoji typed for the about: nothing, an emoji, or a shortcode
/// (`:coffee:`, `coffee`); `None` if it's none of those.
pub fn about_emoji(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Some(String::new());
    }
    if signal_emoji::by_glyph(typed).or_else(|| signal_emoji::by_glyph_ignoring_selectors(typed)).is_some() {
        return Some(typed.to_owned());
    }
    let code = typed.trim_matches(':');
    signal_emoji::by_shortcode(code).map(|emoji| emoji.glyph.to_owned())
}

/// Edits `field` as the composer edits its text; whether the key did.
fn edit_field(field: &mut Input, key: KeyEvent) -> bool {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Backspace if alt || ctrl => field.delete_word_back(),
        KeyCode::Backspace => field.backspace(),
        KeyCode::Delete => field.delete(),
        KeyCode::Char('w') if ctrl => field.delete_word_back(),
        KeyCode::Char('u') if ctrl => field.delete_to_start(),
        KeyCode::Char('k') if ctrl => field.delete_to_end(),
        KeyCode::Char('a') if ctrl => field.home(),
        KeyCode::Char('e') if ctrl => field.end(),
        KeyCode::Left if alt || ctrl => field.word_left(),
        KeyCode::Right if alt || ctrl => field.word_right(),
        KeyCode::Left => field.left(),
        KeyCode::Right => field.right(),
        KeyCode::Home => field.home(),
        KeyCode::End => field.end(),
        KeyCode::Char(c) if !ctrl => {
            let mut buf = [0; 4];
            field.insert(c.encode_utf8(&mut buf));
        }
        _ => return false,
    }
    true
}

/// Keeps a field within its limits as typed, as the GUI's do.
fn limit(field: &mut Input, graphemes: usize, bytes: usize) {
    let clean = field.text().replace(['\r', '\n'], "");
    let cut = truncate_text(&clean, graphemes, bytes);
    if cut != field.text() {
        let cut = cut.to_owned();
        field.set(&cut);
    }
}

impl App {
    /// `/profile`.
    pub(super) fn open_profile(&mut self) {
        self.profile_view = Some(ProfileView::new());
        self.load_own_profile();
    }

    fn load_own_profile(&mut self) {
        let Some(aci) = self.our_aci.clone() else { return };
        let db = self.backend.db().clone();
        self.query(async move { signal_backend::own_profile(&db, &aci).await }, Msg::OwnProfile);
    }

    pub(super) fn on_own_profile(&mut self, profile: OwnProfile) {
        if let Some(view) = self.profile_view.as_mut() {
            view.profile = Some(profile);
            let rows = view.rows().len();
            view.cursor = view.cursor.min(rows - 1);
        }
    }

    /// The backend's answers to what the editor asked.
    pub(super) fn on_profile_event(&mut self, event: Event) {
        if matches!(event, Event::OwnProfileChanged) {
            if self.profile_view.is_some() {
                self.load_own_profile();
            }
            return;
        }
        let Some(view) = self.profile_view.as_mut() else { return };
        match event {
            Event::ProfileSaved(result) if view.saving => {
                view.saving = false;
                match result {
                    Ok(()) => view.go(Page::Main),
                    Err(message) => view.error = Some(message),
                }
            }
            Event::UsernameReserved { nickname, discriminator, result } => {
                if view.username.asked != Some((nickname, discriminator)) {
                    return;
                }
                view.username.reserving = false;
                match result {
                    Ok(reservation) => {
                        view.username.problem = None;
                        // The digits it got, unless typed.
                        if !view.username.custom_digits
                            && let Some(digits) = usernames::discriminator_of(&reservation.username)
                        {
                            view.digits.set(digits);
                        }
                        view.username.reservation = Some(reservation);
                    }
                    Err(problem) => {
                        view.username.reservation = None;
                        view.username.problem = Some(problem);
                    }
                }
            }
            Event::UsernameSaved(result) if view.username.confirming || view.page == Page::Main => {
                view.username.confirming = false;
                match result {
                    Ok(_) if view.page == Page::Username => view.go(Page::Main),
                    Ok(_) => {}
                    Err(problem) if problem.inline() => view.username.problem = Some(problem),
                    Err(problem) => {
                        let username = view.username.reservation.as_ref().map(|r| r.username.clone()).unwrap_or_default();
                        view.error = Some(problem.message(&username));
                        if problem == UsernameProblem::ConflictOrGone {
                            // Desktop asks for new digits after this.
                            view.username.reservation = None;
                        }
                    }
                }
            }
            Event::UsernameLinkReset(result) => {
                view.resetting_link = false;
                if let Err(message) = result {
                    view.error = Some(message);
                }
            }
            _ => {}
        }
    }

    /// Reserves what's typed once typing pauses.
    pub(super) fn profile_tick(&mut self) {
        let Some(view) = self.profile_view.as_mut() else { return };
        if view.username.due.as_ref().is_some_and(|(at, ..)| at.elapsed() >= RESERVE_DELAY) {
            let Some((_, nickname, digits)) = view.username.due.take() else { return };
            view.username.asked = Some((nickname.clone(), digits.clone()));
            self.send(Command::ReserveUsername { nickname, discriminator: digits });
        }
    }

    /// Pasted text goes in the field being typed in, on one line.
    pub(super) fn paste_into_profile(&mut self, text: &str) {
        let Some(view) = self.profile_view.as_mut() else { return };
        let row = view.row();
        let Some(field) = view.field(row) else { return };
        field.insert(&text.replace(['\r', '\n'], " "));
        view.after_edit(row);
    }

    pub(super) fn on_profile_key(&mut self, key: KeyEvent) {
        let Some(view) = self.profile_view.as_mut() else { return };
        let asked = view.asked.take().filter(|(_, at)| at.elapsed() < NOTICE_SHOWN).map(|(ask, _)| ask);
        let rows = view.rows();
        let row = view.row();
        match key.code {
            KeyCode::Esc if view.page == Page::Main => self.profile_view = None,
            KeyCode::Esc => view.go(Page::Main),
            KeyCode::Up | KeyCode::BackTab => view.cursor = view.cursor.checked_sub(1).unwrap_or(rows.len() - 1),
            KeyCode::Down | KeyCode::Tab => view.cursor = (view.cursor + 1) % rows.len(),
            KeyCode::Char('k') if view.field(row).is_none() => view.cursor = view.cursor.checked_sub(1).unwrap_or(rows.len() - 1),
            KeyCode::Char('j') if view.field(row).is_none() => view.cursor = (view.cursor + 1) % rows.len(),
            KeyCode::Char('q') if view.page == Page::Main => self.profile_view = None,
            KeyCode::Enter => self.profile_enter(row, asked),
            KeyCode::Char(' ') if view.field(row).is_none() => self.profile_enter(row, asked),
            _ => {
                let Some(field) = view.field(row) else { return };
                if !edit_field(field, key) {
                    return;
                }
                view.after_edit(row);
            }
        }
    }

    /// Enter on `row`: opens its page, saves, or (after asking) does it.
    fn profile_enter(&mut self, row: Row, asked: Option<Ask>) {
        let Some(view) = self.profile_view.as_mut() else { return };
        if view.profile.is_none() || view.saving {
            return;
        }
        match row {
            Row::Name => view.go(Page::Name),
            Row::About => view.go(Page::About),
            Row::Username => view.go(Page::Username),
            Row::Link => view.go(Page::Link),
            Row::DeleteUsername => {
                let Some(username) = view.profile.as_ref().and_then(|p| p.username.clone()) else { return };
                let ask = Ask::DeleteUsername(username);
                if asked.as_ref() == Some(&ask) {
                    self.send(Command::DeleteUsername);
                } else {
                    view.asked = Some((ask, Instant::now()));
                }
            }
            Row::Given | Row::Family => match view.name_edit() {
                Ok(Some(edit)) => self.save_profile(edit),
                Ok(None) => view.go(Page::Main),
                Err(why) => view.error = Some(why.into()),
            },
            Row::Emoji | Row::AboutText => match view.about_edit() {
                Ok(Some(edit)) => self.save_profile(edit),
                Ok(None) => view.go(Page::Main),
                Err(why) => view.error = Some(why.into()),
            },
            // Desktop's presets fill the page; Save saves.
            Row::Preset(ix) => {
                let (emoji, text) = DEFAULT_BIOS[ix];
                view.emoji.set(emoji);
                view.about.set(text);
                view.cursor = 1;
            }
            Row::Nickname | Row::Digits => self.save_username(asked),
            Row::ResetLink if view.resetting_link => {}
            Row::ResetLink => {
                if asked == Some(Ask::ResetLink) {
                    view.resetting_link = true;
                    self.send(Command::ResetUsernameLink);
                } else {
                    view.asked = Some((Ask::ResetLink, Instant::now()));
                }
            }
        }
    }

    fn save_profile(&mut self, edit: ProfileEdit) {
        if let Some(view) = self.profile_view.as_mut() {
            view.saving = true;
        }
        self.send(Command::SetProfile(edit));
    }

    /// The username page's Save: confirms the reservation, asking first
    /// when it replaces a username (not for a case change), as Desktop.
    fn save_username(&mut self, asked: Option<Ask>) {
        let Some(view) = self.profile_view.as_mut() else { return };
        let Some(reservation) = view.username.reservation.clone() else { return };
        if view.username.reserving || view.username.confirming || view.username.due.is_some() {
            return;
        }
        let current = view.profile.as_ref().and_then(|p| p.username.clone());
        if current.is_some() && !reservation.is_case_change() && asked != Some(Ask::ReplaceUsername) {
            view.asked = Some((Ask::ReplaceUsername, Instant::now()));
            return;
        }
        view.username.confirming = true;
        self.send(Command::ConfirmUsername(reservation));
    }
}

/// The GUI's `nickname_changed`: reserves anew after the pause, or (with
/// nothing typed) clears the reservation, as Desktop does.
fn nickname_changed(view: &mut ProfileView) {
    view.username.custom_digits = false;
    view.username.problem = None;
    let nickname = view.nickname.text().trim().to_owned();
    if nickname.is_empty() {
        view.username.reservation = None;
        view.username.due = None;
        view.username.reserving = false;
        return;
    }
    view.username.reserving = true;
    view.username.due = Some((Instant::now(), nickname, None));
}

/// The GUI's `digits_changed`: only digits, nine at most; none means no
/// reservation until there are some.
fn digits_changed(view: &mut ProfileView) {
    let clean: String = view.digits.text().chars().filter(char::is_ascii_digit).take(DISCRIMINATOR_MAX_LENGTH).collect();
    if clean != view.digits.text() {
        view.digits.set(&clean);
    }
    view.username.custom_digits = true;
    view.username.problem = None;
    view.username.reservation = None;
    let nickname = view.nickname.text().trim().to_owned();
    if nickname.is_empty() || clean.is_empty() {
        view.username.due = None;
        view.username.reserving = false;
        return;
    }
    view.username.reserving = true;
    view.username.due = Some((Instant::now(), nickname, Some(clean)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_about_emoji_is_typed_or_named() {
        assert_eq!(about_emoji(""), Some(String::new()));
        assert_eq!(about_emoji("☕"), Some("☕".into()));
        // A name gives the emoji as the picker would.
        assert_eq!(about_emoji(":coffee:").as_deref(), Some("☕\u{fe0f}"));
        assert_eq!(about_emoji("coffee").as_deref(), Some("☕\u{fe0f}"));
        assert_eq!(about_emoji("not an emoji"), None);
    }
}
