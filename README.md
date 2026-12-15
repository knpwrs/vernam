# Vernam

An unofficial native Signal client, built with Rust and [GPUI](https://gpui-kit.com). It links to your phone as a secondary device, the way Signal Desktop does. It's named after Gilbert Vernam, whose 1917 teleprinter cipher, given a random key used only once, became the one-time pad, which Claude Shannon proved unbreakable in 1949. It was called Signal GPUI, then briefly Ziggy, until October 2026; the first launch under the new name moves that app's data over.

![Vernam in demo mode: the chat list and a group chat](docs/screenshot.png)

## A fraction of the memory

Signal Desktop is an Electron app: a main process, a renderer and four helpers. Vernam is one native process. In an Activity Monitor spot check (Memory column, same account, both apps open), Vernam used 121 MB, about 12% of the 1,038 MB that Signal Desktop's six processes used.

It stays small as you use it:

- The timeline and chat list only lay out and draw the rows on screen.
- A chat loads 60 messages at a time as you scroll back, and drops them when you switch chats.
- Decoded photos live in a per-chat cache with a 256 MB budget, freed when you switch. GPUI's default would keep every decoded image until the app quits.
- Looping GIFs share a 256 MB budget of their own.

## Feature parity with Signal Desktop

The goal is to do what Signal Desktop does, the way it does it. When behavior is in question, the answer comes from reading Desktop's source, and the code cites the file it follows. That covers the everyday things (messages, replies, reactions, edits, deletes, mentions, formatting, stickers, GIFs, link previews, voice messages, disappearing messages, pins, groups) and the less visible ones:

- **Voice and video calls**, 1:1 and in groups, with screen sharing, through RingRTC, the calling library Desktop uses.
- **Stories**: viewing, posting text, photo and video stories, replies, and story privacy from your phone.
- **Message history when linking**: like Desktop's "link and sync", your phone sends your history, which is downloaded, decrypted and imported.
- **Sync with your other devices**: pins, archived, muted and unread chats, blocks, hidden stories and settings go through Signal's Storage Service, editing only the fields that changed and keeping the ones this client doesn't know.

Where Signal's server turns features on or sets limits through remote config, this client reads the same config and follows it as Desktop 8.34 would. `todo.md` lists what's left.

## Beyond Signal Desktop

- **Several accounts at once.** Signal Desktop links one account. Here, File → Add Account… links another, each as its own linked device with its own encrypted database and Keychain key. All of them stay connected: messages, notifications and calls arrive for every account, and the Dock's badge counts every account's unread chats. With two or more, the tabs' rail lists them with their unread counts, and Ctrl-Cmd-1 to 9 switch between them. While one account is in a call, calls to the others are answered "busy", as Signal does during a call. Unlinking an account removes it and its data when there are others. Each account runs its own backend thread, so each adds to the memory figures above, which are for one.
- **Lossless image optimization.** Signal Desktop redraws every image except GIFs, and past 0.2 MiB sends it as a JPEG at quality 0.7 scaled to at most 1600 pixels (`ts/util/scaleImageToLevel`). Here, images are shrunk without changing a pixel: PNG with [oxipng](https://github.com/shssoichiro/oxipng) at its maximum preset, JPEG with a lossless transcode in Rust ([libjpeg-turbo-rs](https://github.com/developer0hye/libjpeg-turbo-rs)), location metadata removed, colour profile and rotation kept. TIFF and BMP, which macOS often puts on the clipboard, become PNG losslessly. Photos you receive are made smaller on disk once they're saved and shown, with their metadata (oxipng drops only Apple's `iDOT` decoding hint), where Desktop keeps them byte for byte. Since anyone can send a JPEG, and a link preview's image comes from any website, JPEGs are transcoded in Rust rather than in mozjpeg's C, and the result is kept only if [zune-jpeg](https://github.com/etemesi254/zune-image) decodes it to the same pixels as the original. A received photo is made smaller if it's a JPEG or PNG shown as a photo, not view-once, at most 50 megapixels (a PNG at most 64 MB once decoded, about 16 megapixels with transparency), undamaged (for a JPEG, checked a little more strictly than libjpeg checks), not animated, without Content Credentials (whose signature covers the file's bytes), and with nothing after the image (an Ultra HDR gain map or a motion photo's video stays as it came). A JPEG must also be 8-bit and Huffman-coded, with at most 100 scans. A JPEG you send that the transcoder doesn't take (over 50 megapixels, damaged, 12-bit or arithmetic-coded, among others) goes with only its metadata removed, its image data copied byte for byte. The setting in Data usage covers both; Off sends with metadata removed and keeps received photos as they came.
- **Scheduled messages.** Signal Desktop can't schedule a message; Signal Android can, from a long press on Send. Here, press ⌘⇧Enter, pick Schedule message… from the composer's + menu (hidden while a link preview shows), or right-click Send in the expanded composer, then pick in an hour, tonight at 8, tomorrow at 8 AM, or any date and time. The draft keeps its formatting, mentions, reply, link preview, photos and files. The text waits in the account's encrypted database; the photos and files wait in the account's `scheduled` folder, unencrypted like downloaded attachments. A bar above the composer counts the chat's scheduled messages and lists them to send now, reschedule or delete. The app sends them itself, so it has to be running: a message that comes due while it's closed or offline goes once the account is next online and caught up. When it comes due, it's checked as Send would check it: in a chat you've since blocked or left, or one that only admins can post in, it waits, and a changed safety number waits for you to confirm.
- **Later.** Signal has no way to keep a message to come back to; this works like Slack's Later. Right-click any message and choose Save for Later, and it's listed in the Later tab, below Stories in the tabs' rail, whose badge counts the messages not yet completed, with its chat, who sent it and what it says. A click opens the message in its chat beside the list. Hovering a row shows Mark complete and Remove from Later (also on its right-click menu); completed messages move to the Completed filter, which can be emptied at once. The list is kept in the account's encrypted database and nowhere else: it isn't synced to your phone or other devices, and nobody is told. A message deleted for you, deleted for everyone (unless Keep deleted messages kept it), disappearing, or in a deleted chat leaves the list. There are no reminders. The list and its actions are covered by a headless UI test against the demo; it hasn't been tried with a real account.
- **Links without tracking.** Paste a link that carries tracking parameters (`utm_source`, `fbclid`, YouTube's `si` and `is`) and a bar above the composer offers to remove them; ⌘Z puts them back. With Remove tracking from pasted links on (Settings, Chats), they come off as you paste. The rules are [ClearURLs'](https://clearurls.xyz) (about 200 sites and a list of parameters removed everywhere), through the [`clearurls`](https://crates.io/crates/clearurls) crate, plus YouTube's `is`, which ClearURLs doesn't list. Only the parameters are taken out and the rest of the link stays as you pasted it, except that a redirect link (YouTube's `/redirect?q=…`, say) becomes the address it leads to. Links you type aren't offered for cleaning, nor are links in messages you receive (Remove does clean an earlier copy of a pasted link in the same draft). A link with tracking, typed or pasted, gets no preview, since fetching one would send the tracking along; dismissing a pasted link's offer with ✕ lets it have one while it stays in the draft. Text stories have no offer, but the same preview rule: a link with tracking in a story's text gets no preview, and one added with the story's link button is added without its tracking. Signal Desktop sends links as pasted.
- **Reply from a notification.** Notifications have a reply field and Mark as Read. Desktop's only open the chat.
- **Emoji search that tolerates typos.** An [`fst`](https://docs.rs/fst) index over names, keywords and shortcodes answers in 2 to 45 µs, matches words in any order, allows one typo (`smlie`), and ranks by your own use.
- **A terminal app.** `vernam-tui` runs the same backend in a terminal: the chat list, chats with their photos and stickers drawn inline, sending messages and files, and voice and video calls, 1:1 and group. It's a linked device of its own, with its own data directory (`io.github.knpwrs.Vernam-TUI`) and Keychain item (`vernam-tui`), so it can run beside the app; `--shared` opens one of the app's accounts instead, while the app is closed. Each account's directory is locked by whichever of the two has it open. Pictures and video go through [ratatui-image](https://github.com/ratatui/ratatui-image), which uses kitty's graphics protocol, iTerm2's, sixels or half blocks, whichever the terminal answers to. Video frames replace one kitty image per tile, sent through shared memory where the terminal reads it (Ghostty and kitty do), up to 30 frames a second; elsewhere they're scaled to at most 640 pixels across and sent compressed, up to 15. Tested on the demo: headless tests draw its chats, photo and a video call in half blocks, and in Ghostty its photos and the demo call's moving test pattern drew through kitty's shared memory. It hasn't been linked to a real account, and no real call has been made with it. Reactions, replies, editing, stories, settings and notifications other than the terminal's bell aren't there.
- **Developer conveniences.** An offline demo mode, separate profiles, and opening without taking focus (see Running).

## How it's built

| Crate | Role |
| --- | --- |
| `crates/app` | The GPUI interface |
| `crates/tui` | The terminal app, on [ratatui](https://ratatui.rs) |
| `crates/profile` | Where each account's data is, its database key, and the lock that keeps the two apps off one account |
| `crates/backend` | Signal networking on its own Tokio thread, through [presage](https://github.com/whisperfish/presage), libsignal-service-rs and [libsignal](https://github.com/signalapp/libsignal). The interface talks to it with commands and events |
| `crates/store` | The app's SQLCipher database: chats, messages, full-text search, stories, settings |
| `crates/calls` | Calls, on RingRTC with Signal's prebuilt WebRTC |
| `crates/emoji` | The emoji table and search index, generated at build time from emojibase |
| `vendor/` | presage and libsignal-service-rs with the changes this app needs, such as receiving and sending stories (`vendor/README.md`) |

## Running

Building needs `cmake` (BoringSSL, for contact discovery) and `protoc` (RingRTC and libsignal's `spqr`), and GIFs and video posters need `ffmpeg`: `brew install cmake ffmpeg`, then `mise install` for the `protoc` pinned in `mise.toml`. mise's `protoc` is the upstream release binary; Homebrew's links Homebrew's abseil and stops starting when abseil upgrades ahead of it. The first build downloads Signal's prebuilt WebRTC (about 28 MB) into `target/webrtc`.

```sh
cargo run --release                                              # your account: scan the QR code with Signal on your phone
SIGNAL_GPUI_DATA_DIR=/tmp/sg cargo run                           # a separate profile, its key in a file rather than the Keychain
SIGNAL_GPUI_DEMO=1 SIGNAL_GPUI_DATA_DIR=/tmp/sg-demo cargo run   # made-up demo data; never connects to Signal
SIGNAL_GPUI_BACKGROUND=1 …                                       # open without taking keyboard focus

cargo run -p vernam-tui --release                                # the terminal app, linked as a device of its own
cargo run -p vernam-tui --release -- --shared                    # the terminal app on the app's account (the app closed)
cargo run -p vernam-tui -- --demo --data-dir /tmp/tui-demo       # the terminal app on the demo
SIGNAL_GPUI_DATA_DIR=/tmp/sg cargo run -p vernam-tui -- --shared  # the terminal app on the separate profile's account
```

`mise run tui` runs the terminal app (arguments pass through: `mise run tui --shared`), `mise run tui-demo` runs it on the demo with its data in `target/tui-demo`, and `mise run tui-build` builds `target/release/vernam-tui`. In the terminal app, F1 lists the keys, and `/` in the chat list searches chats, contacts and messages, as the app's search box does (Enter on a message opens its chat there); `/attach <file>`, `/call`, `/video`, `/poll`, `/vote 1 3` (in the newest open poll, by the numbers it shows), `/endpoll`, `/accept` (a message request), `/archive`, `/unarchive` and `/download` are typed in the composer, which suggests these commands, `:shortcode` emoji and, in groups, members to @mention as the app's composer does (↑↓, then Enter or Tab); as in the app, the chats wait behind a progress screen while the message history transfers after linking and while the messages that came while it was closed are read; archived chats sit behind "Archived chats" at the end of the list, as in the app. As in the app, a picture downloads as it arrives if the auto-download settings say so, and otherwise when asked: `/download` fetches the ones on screen. `SIGNAL_GPUI_DATA_DIR` names the app's data directory here too, so it goes with `--shared`; the terminal app's own separate profile is `--data-dir`. The terminal asks for the camera and microphone the first time a call uses them, in its own name. Its logs are in the `logs` folder of its data directory; with `--shared` and `SIGNAL_GPUI_DATA_DIR`, in that directory's `logs/terminal`.

Each account's data is in `accounts/<id>/` in the data directory, beside the app's logs and window position; the first launch of a build with accounts moves the one account's data there. The database key lives in the login keychain, and Keychain access depends on the app's code signature: unsigned builds ask for your password after every rebuild. A free "Apple Development" certificate from Xcode stops that, and `scripts/bundle.sh` signs with it. [docs/signing.md](docs/signing.md) has the steps.

macOS only shows notifications, and only grants camera and microphone access, to an app bundle. `cargo run` runs the app from `target/<profile>/Vernam.app`; for a build you start yourself, `scripts/bundle.sh` makes the bundle. `mise run bundle` does both: it builds release and makes `target/release/Vernam.app`.

GIF search needs your own Giphy API key (free at developers.giphy.com), pasted in the GIFs tab or set as `GIPHY_API_KEY`. Signal Desktop's key belongs to Signal, so it isn't used here.

## Tests

```sh
cargo test --workspace        # store, mapping and backend tests, and headless GPUI tests against the demo
cargo bench -p signal-emoji
```

## License

AGPL-3.0-only (see `LICENSE`), as libsignal, libsignal-service-rs and presage require. Third-party notices are in `NOTICE`. This is an unofficial client, not affiliated with Signal.
