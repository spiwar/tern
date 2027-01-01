# Tern changelog

User-facing changes per released version. New notes go under `## Unreleased`;
`tools/build/release.sh` turns that into the `## <version>` section of the
`v<version>` tag it pushes, which CI publishes with the build and the
Discord build announcement shows. `bun run fix:changelog` moves notes added to
an already released section back under Unreleased. To write notes,
`bun tools/build/release-context.ts tern <version>` dumps the version's commits
and the omp prompts behind them. The file is baked into Tern: after an update,
the first launch opens the sections since the last version launched as one
note, each `### <kind>` and its `#### <area>` subsections merged across
versions (`src/changelog.rs`).

## Unreleased

### Added

- **Session colors**: pick a color for any session from its menu, the Rename session popover or mobile session actions; the active session's color tints the top bar, column head or dock capsule
- **Comments on documents**: comment on text in rendered Markdown and PDFs, or on a box drawn on a PDF page, then send them all to an agent at once
- **Terminal Glimpse**: open a shell over the current tab from the palette or a shortcut, and hide it without stopping it
- **Password notices**: a command waiting for a password in a pane you are not looking at shows with your other waiting items, with a sound and notification (on by default, Settings › Agents › Notifications)
- **Resizable Summon**: drag the quick terminal's edges to set its size, or down to a line to grow with output (macOS, Windows, some Wayland desktops); Distance from the top lowers its Drop card
- **HTML pages**: clicking an HTML file in Files shows its page; Source (⌘E, Ctrl+E) switches to its text and back, and Use selection for find stays in the context menu
- **Images in notes**: paste a screenshot into a note on any host; on this computer, drop image files on a note or pick them with `/` › Image, in Markdown files too
- **Pane and tab IDs**: paste one into ⌘K, ⌘-click one in terminal output, or open a `tern://pane/ID` or `tern://tab/ID` link to go there; Copy tab ID is in a tab's menu and the palette
- **Session start folder**: give a session its own folder instead of the computer's Start folder, which is now called Global start folder
- **Files on the right**: keep the Files pane at the window's right edge, opposite side tabs (Settings › Files & Editor › Files pane › Side of the window)
- **Exclude files**: hide files and folders by name or glob in the Files pane, even while hidden files show (Settings › Files & Editor)
- **Default Files block view**: start new Files blocks in Grid, List, Columns or Gallery (Settings › Files & Editor)
- **Show all unchanged lines**: a Git diff header button (⇧Z) opens or folds the whole file around the changes; the scrollbar then marks changes to click, and hunk headers step back
- **Review a branch from a shell**: `tern review --base BRANCH` opens the checkout's branch review against that base in its own tab, with `--name` and `--focus`
- **Elixir and C# language servers**: with elixir-ls or csharp-ls 0.30.0 or newer installed, these files get completion, go to definition, hover and diagnostics, including Dialyzer's for Elixir
- **Use .vimrc**: opt into custom Vim shortcuts and system clipboard sharing on desktop in Settings › Files & Editor
- **Copy command and output** in a shell's right-click menu and the command palette, with Command blocks on (Settings › Terminal)
- **Videos and downloads in the web client**: it plays the videos your browser supports, with sound, and Download in the Files pane saves files to your computer
- **Function folders in the disassembler**: folders made in IDA show in the Functions list, right-click to create, rename, delete or move; you can also hide functions without a name of their own
- With Command blocks on, the toolbar that stays at the top of a long output names its command; click it to go back to the command
- Open a context menu with the mouse, drag to an item and release to choose it without a second click
- Choose Don't ask again when quitting or closing a window leaves programs running, or turn off Settings › Sessions › Confirm before quitting
- Turn off Settings › Files & Editor › Edit rendered Markdown to read without making changes, open links with one click, and edit in Source
- Send to Agent… in the Files pane accepts folders, and several files or folders together
- Pinch to zoom into slides and drag to pan; switching slides fits the new one to the view
- Settings › Appearance › Background shows thumbnails beside filenames and a larger preview before you apply an image
- Connect a language server for any file extension and choose where its workspace starts in `settings.json`; its command can start with `~/` for a server in your home folder on the file's host
- Close a GitHub block with the × at the right end of its toolbar
- `tern new tab SESSION --create` makes the session when it is missing, with the new tab as its first
- **Your own STUN servers**: Settings › Hosts › Direct connections replaces the built-in ones with yours, or asks none
- **Nix flake**: install or run Tern with Nix on Linux (x86-64, ARM64) and Apple silicon macOS; Nix compiles it on your machine and manages its updates

#### omp & agent chats

- **OpenCode**: type `opencode` in a Tern shell or pick it in the palette to chat in Tern; moving a chat to another folder starts a new session. Rename a custom agent with the id `opencode` before updating
- **Pi**: type `pi` in a Tern shell or pick it in the palette to chat with it in Tern; before updating, rename a custom agent with the id `pi` in Settings › Agents › Custom agents
- **`/btw` in Antigravity chats**: ask a side question and read the answer in a note, without touching the running turn or the chat
- **Wake on focus**: optionally wake a hibernated pane once you've stayed on it for a second (Settings › Agents › Wake on focus)
- **Numbered lists continue themselves**: ⇧↩ (Shift+Enter) after `1.` in the composer starts `2.`, and on an empty item ends the list
- **Reply with Selection** can be run from the command palette and bound to a key in Settings › Keyboard
- Copy an image in an omp chat from the viewer's toolbar or with Copy Image in its context menu, even when the work is folded
- Click a chat's chip in omp's composer to open that chat, as in a sent message (desktop only; needs an omp version that links its chips)
- Click the Spotlight total beside "Worked for" to choose among all the results it saved tokens on and open their comparisons (needs an omp version that supports it)

#### Tabs

- **Alerts** in a tab's menu, or in ⋯ on a phone, mutes the tab or lets its notifications through again, and a crossed bell marks a muted tab
- **Parked panes per tab**: Settings › Appearance › Show parked panes can keep each parked pane's card in the tab it was parked from instead of every tab
- Swipe left with two fingers to hide side tabs or right to show them (Settings › Terminal › Scrolling turns this off); swipes and ⌘B also work with Rail's own tab column
- Hold or right-click **+** to open omp in a new tab, or drag its icon onto a pane to split it
- Right-click a session heading, a tab or empty space in the sidebar to start a new session
- Drag a parked pane, or a block by its grip, onto empty space in the tab bar, or in side tabs grouped by session, to give it a new tab in that session

#### Git

- **Interactive rebase**: reorder, reword, squash or drop commits in a plan you review before it runs, or pick several onto another branch (computers only)
- **Conflict resolver**: pick Ours, Theirs or single lines side by side and edit the result, or open your merge tool, then continue, skip or abort (computers only)
- **Blame**: show who last changed each line beside a diff or file, and follow a file's history through renames with File History
- **Edit in place**: change a file of the working tree inside a Git block, and stage single lines with a click
- **Graph**: choose, order and resize its columns, filter by author, pin, solo or hide branches, and drag a branch onto another to merge or rebase
- **Commit messages**: skip hooks, sign, add co-authors and start from your commit template
- **More from menus**: worktrees, submodules, tags, upstreams, stash messages, patches, shallow clones, branch cleanup and repository maintenance
- **Stash changes around Git operations**: pull, checkout, merge and rebase set your uncommitted changes aside when needed and put them back, and Undo brings back discarded files (Settings › Git turns it off)
- Git asks for a missing password or passphrase in Tern, explains a repository it does not trust, and offers Pull and retry when a push is rejected
- Draft a prompt for your agent from a pull request's review threads or failing checks, to read and send yourself
- More keys in Git blocks: H goes to HEAD, ⇧H to the upstream, ⌘L (Ctrl+L) fetches, ⌥H (Alt+H) shows a file's history
- **Keyboard shortcuts**: ⌘/ (Ctrl+Alt+/) lists every shortcut with a search
- Blame, interactive rebase, the conflict resolver, graph filters and most new Git actions need this version on a remote host too; Tern says so when the host is older (Settings › Hosts updates it)

#### Browser blocks

- **Tern for localhost**: Settings › General › Links › Open web links in can open `localhost` links in Tern and every other site in your default browser
- **Browser proxy**: Settings › General › Browser › Proxy loads web pages through an HTTP or SOCKS5 proxy, keeping each profile's cookies (macOS without ABKit, and Linux)
- Drag a link from another app onto a browser block to open it in the current tab
- `tern browser` scripts can target a specific connected window, even with a local one open: list them with `{"op":"clients"}`, then wrap the request in `{"op":"on_client","epoch":"…","conn":3,"request":{"op":"blocks"}}`

#### Plugins

- Plugins can add actions to the right-click menu of a tab, or of several selected tabs, with `tern.chrome.tab_item`
- Window plugins can read what each pane's program reports with `cx.session:panes()`, follow it with `status_changed`, and see the program in front with `foreground_program` (macOS and Linux hosts)
- Plugins can open a tab in a named session, created when missing, with the `session` option of `cx.layout:new_tab` and `cx.layout:tab`; `focus = true` on a pane in a `cx.layout:tab` spec focuses it
- `cx.agents:list()` and `tern inspect --json` name the session of each open agent chat as `acp_session`, so a plugin or script can reopen the same conversation
- Plugin panes can update visible rows while you scroll instead of waiting for you to stop
- `cx:pick` and `cx:prompt` can open like the command palette (`placement = "window"`)
- Programs can draw an icon over the first character of an editor decoration or Markdown mark (`leadingIcon`), and plugins can draw a crossed bell with the `bell-off` icon
- Window plugins and Carly can read conflicts and blame, and prepare a commit message or a rebase plan that you confirm, with `cx.git`
- `cx.github` reads the pull requests loaded in Tern and opens GitHub blocks

#### Remote

- **Use Stencil's relay**: turn it off in Settings › Hosts to connect only over your own network or VPN, never through the relay or outside servers
- Screen blocks control a host running Hyprland, not just show it, when a whole monitor is shared; hosts whose portal only shares the screen ask for approval once more
- Opt in to keep remote hosts awake during active use with `remote_sleep` in the host's `settings.json`
- `tern park` and `tern unpark` work on a remote host with no Tern window of its own, even while nobody is connected to it
- `tern remote pair --addr IP:PORT` puts up to four direct addresses in the pairing link and QR code

#### Carly

- Settings › Carly › Voice can hide the voice transcript card without hiding the orb or changing the conversation in the Carly block

#### macOS

- Use the right Option key as Control with Settings › Keyboard › Modifiers › Right Option as Control (off by default; web pages keep normal Option)
- Settings › General › Browser › Pass trackpad pinch to web pages lets canvas apps and maps zoom themselves (WPE WebKit pages only, off by default)

#### Windows

- **tmux on Windows**: native Windows builds of tmux work in a pane as on macOS and Linux, with Tern's own status line, natively drawn programs such as omp, and new panes in the right directory
- **Autoscroll**: click the mouse wheel in a chat, scrollback, file or diff and move the mouse to scroll, or hold it while moving
- **Copy or paste** for right-click: copies and clears a selection, else pastes; programs that use the mouse get the click (Settings › General › Selection)
- Processes shows an app's own icon when Tern has none for it

#### iOS & Android

- **Select text in chats**: hold a word in a message on a phone to select it, with Copy, Select Paragraph and Select Message; ⋯ opens the message menu, now with Quote, Ask Aside, Find and more
- **Share links and text to Tern**: send a web page or selected text from another app to an agent chat, or pick New chat to start an agent with it waiting in the prompt
- **Report from the phone**: search for Report performance issue to send a 20-second recording of a slowdown, or Report issue or feature request… to send feedback with a screenshot
- Browser blocks and web pages in agent replies open inside Tern on Android
- On Android, your keyboard can correct, suggest and swipe words in agent prompts in terminals, such as Claude Code's (Settings › Keyboard › Your keyboard's autocorrect in agent prompts)
- The key row can stay out of chats, where **+** then has New line and Escape, or hide everywhere (Settings › Keyboard › Key row › Show key row)
- New (+) lists the blocks your computer's plugins offer, under Plugins
- Swipe sideways on an omp question to go to the next or previous one; a swipe never answers or submits
- In an empty omp composer, Space on the on-screen keyboard accepts the suggested next message

### Changed

- Tern keeps fewer idle worker threads on machines with more than 8 CPU cores
- Resizing windows and panes that show long lists of text rows is faster
- **App icon**: Tern has a new default icon, Stencil Minimal (black with cyan wings and a pink bar), plus 10 alternates such as Obsidian, Paper and Aurora Indigo in Settings › Appearance › App icon
- On desktop, Tern's window opens faster, most of all in dark mode or with many plugins installed
- Command palette search lists exact names first, then names with a word that starts with your text, and finds panes by their tab's name and folder too
- Open scrollback in editor opens a Tern editor block by default on desktop, with an External editor choice in Settings › Terminal › Scrolling
- Links to a range of lines (`src/app.rs:10-20`, `src/app.rs#L10-L20`) open the file with those lines selected, and link previews mark them all
- In dark themes, picture-in-picture and other floating blocks stand out with a lighter edge, as do windows with Tern's own title bar on Linux
- ⌘-click (Ctrl-click on Windows and Linux) on a canvas object, even inside a group, adds it to or removes it from the selection instead of replacing the selection
- On macOS, Windows and Linux, connecting to a host by its endpoint id asks your router (UPnP, NAT-PMP or PCP) for a temporary port, so more connections are direct
- Tern uses less CPU and GPU while its window is in the background: working tabs and chats hold their animations still
- Newly opened windows use less video memory at many sizes until enlarged, and idle windows on macOS use less memory, most noticeably after scrolling or animations
- Windows open with less graphics memory and fewer threads, and parts of a window that fade or slide take less work to repaint
- Terminal notifications sent in many pieces use less memory, especially when they include a large icon
- Colored terminal output, accented, Greek and Cyrillic text, and programs that redraw the whole screen take less CPU

#### omp & agent chats

- New ACP chats start on the model and thinking level you last picked with that agent in Tern, before the default in the agent's own settings
- Console chats no longer show triple-backtick fences around commands, code and diagrams, and follow Chat width (Settings › Appearance › Programs)
- A hibernated chat shows in full color as soon as it's back, without finishing the wake animation first
- Commands in an agent chat's `/` list have their own icons
- The Agents tray shows the finished count in a narrow bar to the right of its other cards, leaving more room for running and failed agents
- In Claude Code ACP chats, `/resume` opens the session list when the agent has no command of its own by that name
- Streaming replies use less CPU in long chats: the code, table or list above the line being written is no longer drawn again with it

#### Tabs

- Inactive colored tabs show a tint instead of a dot on desktop; selected tabs in Rail and the vertical list keep their dot, as does the phone drawer

#### Git

- ⌘W (Ctrl+Shift+W) in a Git block with a file open closes the file first, then the block; both ask before unsaved edits are lost

#### Browser blocks

- With one browser page focused, ⌘T on Mac opens a browser tab instead of a Tern tab; Ctrl+T opens a browser tab on Windows and Linux

#### Plugins

- TypeScript SDK apps can update long views faster by reusing unchanged nodes between renders

#### macOS

- Large windows use less GPU time for small updates far apart, such as a blinking cursor or animated progress indicators
- Windows open with their content already drawn, instead of showing up empty first
- Tern draws its first text sooner after launch, and opens with less CPU and memory from the second launch of a version on

#### Windows

- GitHub blocks and pull request badges fall back to `gh` in WSL when `gh` is not installed on Windows
- Title-bar buttons grow when you fold a 2-in-1 into tablet posture and return to their usual size in laptop posture

#### Linux

- Tern opens a little sooner on NVIDIA graphics cards

#### iOS & Android

- On Android, the first start after an update is faster
- H.264 videos on Android can use hardware decoding on Qualcomm and MediaTek devices that previously fell back to software
- Picking a font in Settings lists every family you have instead of the first 40, and says you can type a name to filter

### Fixed

- Connections to remote hosts stayed on the relay when one side used IPv6 or sat behind a strict router, or the computer had just woken or changed networks
- Blank screenshot tiles in agent chats when a picture's middle is empty, and dark transparent pictures vanishing on dark themes
- The window could freeze shortly after launch or while Carly saved task history on a slow disk, or when a window plugin listed panes as a remote pane processed output
- Windows could stutter as a pane went to sleep, closed or failed to start, or as an image arrived in a chat
- A file reopened while still opening, or opened just as another window closed it, could stay empty, stop updating or no longer save what you typed
- Zooming or changing a setting could undo unrelated changes made in `settings.json` or from the tray, and another window could undo resizing the Files pane
- Full-screen windows on macOS and Windows came back from an update or restart out of full screen, sometimes on another display and too large to move; windows also no longer jump from the default position when their saved one is ready at launch
- Edit predictions could linger after Select All, a caret jump or typing over them on a phone, letting Tab insert text at the old spot, and could appear in unfocused editors or after being turned off in Settings
- Edit predictions could take over Tab in a snippet or fail to appear after an IME or the Command Palette; they and inline AI could trigger from rendered Markdown's hidden source or include snippets from closed files
- The cursor takes the color a program or shell sets for it, and keeps it when a window reattaches
- Bold and light text in Chinese, Japanese, Korean and other scripts your font lacks no longer draws at regular weight
- Terminal programs that listen for keys being let go, such as games, never heard it, nor repeats, bare Shift, Ctrl and Alt, or the keypad's own keys
- Clicks and drags landed left of the pointer in terminal programs that read the mouse in pixels, and letting go of one of two held buttons could leave the other down
- Terminal programs could skip text when changing its formatting across lines or change text outside the scrolling area
- Keys typed just after a terminal paste could reach the shell before the pasted text, and pasting and running several commands at once in fish could print an error
- Tab completion could insert stray text on the command line in Git Bash or when a phone and computer shared a terminal
- Native command output could disappear when a shell plugin such as Oh My Zsh’s `timer` printed the elapsed time above the prompt
- Commands whose lens is off in Settings › Lenses, such as `git diff`, open your pager again, and links and file paths in a lens's Raw view can be opened
- curl output picked the wrong view or stayed plain with some options (`curl -XPOST`, `curl -so -`, `curl -d -h`), and `opencode --help` ran its subcommands together
- A file path clicked in a terminal could still open after you chose a menu item, dropped something, swiped with three fingers or clicked a notification
- A login shell that printed a lot could delay startup or leave programs without the expected `PATH`, and one still starting could leave the first project without its language server
- New tabs from a folder you may not enter, such as `/root`, start at home instead of failing, and picking one for an agent chat shows a warning instead of moving the chat
- Sleeping programs that resume through a wrapper such as `/usr/bin/env` no longer fail to wake with "The program did not resume"
- A pane kept open with `tern keep-open` closed after its next exit once you restarted it with Enter
- Changed words in git and pull request diffs showed as a row of small blocks, one per token, instead of one highlight
- **Recorded changes** ignored Settings › Appearance › Edits and always opened unified; with Split it now opens side by side where that fits
- Staging or unstaging part of a file could clear Git's record of unresolved conflicts in other files
- Git diffs of an image replaced by a symlink, and AI staging of untracked symlinks, no longer read the file the link leads to, which could be outside the repository
- An ovnfs checkout's review opened from Files › Changes no longer closes when you click or scroll in that pane; a file clicked there shows in it
- Files › Changes and the Git graph could miss uncommitted work when a repository had more than 16 ovnfs checkouts open
- In Files, right-clicking below the tree now creates and pastes at the root, and dragging a parent folder in a compact row moves that folder, not the one inside it
- Project search could show duplicate result lines for end-of-line regex matches or falsely match inside non-ASCII words when matching whole words
- Copy could include unselected text when a page reordered or removed selected paragraphs, and Copy as Markdown left out text before the first titled tab, column or card
- Rendered Markdown could shake and refuse to scroll after opening at a change or jumping to a line; lists, and the + and drag grip at other text sizes, now line up
- The Find box closes when you switch from a floating Markdown editor to another file in the Files sidebar
- Notebooks whose first save failed or was cancelled could never finish saving to the same place, and choosing Reload when the file had changed on disk emptied them
- PowerPoint slides show their layout or master background, tables have rows of the right height with their text, and charts saved with a fallback picture show it
- AV1 videos in MP4 files could stop instead of looping or replaying; on Android, some H.264 videos did too, didn't play, or showed corrupted frames after seeking
- In Settings, the sidebar highlight no longer blanks or jumps as the selection slides, and the title, search and version line stay put while the pages scroll
- Searching settings for a shortcut preset such as `kitty` or `tmux` did not find Shortcuts, and the Markdown view switch shortcut was mislabeled Use Selection for Find
- Repeated options in pickers could overlap other rows, including `off` and `low` in omp's `/effort` menu
- Misaligned Split and other button rows in menus with a checkable item, uneven Branch and Directory widget cards, and a cut-off highlight around your account picture
- Vietnamese now covers the guided tour and demo, media and PDF players, Inline AI, blame, lens badges and surface counts, Android's Allow session button follows the chosen language, and Processes headers no longer collide in languages with longer labels
- Tern could wrongly report a failure during an update: of the session daemon on macOS, or of a remote host that two open windows both tried to update
- Tern's background process kept waking up many times a second while a slow disk held up saving your session
- Tern could open repeatedly when a `tern:` link went unhandled or a plugin redirected it back to Tern
- A program's settings pane could show a crash page when a number's minimum was above its maximum, or when searching labels with characters such as İ, which could also miss highlights
- SQLite plots with a logarithmic axis no longer freeze or crash Tern when zoomed far out or given extreme values, and show values below 0.001
- Interrupting an animated terminal image frame upload with a new image upload no longer freezes the pane in an animation loop
- Accepting a deeply nested snippet or cycling through its repeated choices could crash the editor, and replaying a Vim macro that called other macros could freeze it
- A malformed format request from another program could stop files from opening and saving until Tern's daemon restarted, and read-only connections could run formatters
- A PDF with very large alphabetic page numbers could use up memory when opened, and Go to Page ignored numeric page labels above the page count
- Some damaged, malicious or complex PDFs could crash or freeze Tern, use gigabytes of memory, or leave a page blank when opened or searched
- PDF pages with a reversed Lab color range and some JPEG previews stayed blank or showed misplaced colors, and some PIZ-compressed OpenEXR images never opened or could crash Tern
- Some glTF, FBX, COLLADA and USD models could crash the preview, and a VRML model with a shape too large to draw never finished loading; the rest of it now shows
- Opening some malformed or repetitive 3D models, SVGs, XAR archives, Debian packages, EPUBs, `.xls` files and JSON or JSONL tables could use excessive memory
- Some CBOR and MessagePack files, package manifests and lockfiles, `.gitattributes` files, and JSON, YAML or TOML files with a self-referring schema could hang Tern
- Deep nesting in GitHub Actions workflows, archives, Rust files' symbol outlines, and MP4 or QuickTime audio metadata could crash Tern
- Some diagrams with a very large grid, TikZ drawings and SVGs could crash or hang Tern or use up memory; a single TikZ arc now accepts up to ten turns
- A Chrome trace with many events ending at the same time, or empty or non-English headings in `dig` or `helm status` output, could crash Tern
- Unsaved changes Tern had kept could be lost when you previewed, hovered or closed their file, or opened it as a notebook, board or SQL file; closing one as it opened could also bring back discarded ones
- Persian, Arabic and Hebrew no longer show their letters in reverse order in terminals; Settings › Terminal › Right-to-left text also covers full-screen programs or turns it off
- Tern and omp updates could wait up to half an hour for a smaller patch; they now download the whole build after about 3 minutes at most
- Files opened at a line could show it cut off or off screen, and links to a line of an SVG, diagram, Org, reStructuredText or AsciiDoc file showed it drawn without going to the line
- Markdown links to a heading that starts with a number (`guide.md#3-setup`) went to that line instead, and links to dropped files broke when their name held `#`, `?` or `%`
- Uncommitted changes to files under 256 KB offered no unchanged lines to expand in the Git diff
- Pressing Enter in the find bar or another text field restarted the focused pane's exited shell
- In a shell that had exited, the command palette's Copy command and Copy output did nothing, and a right-click opened no menu
- Select All in a terminal left out a finished command block that was its first or last output
- In Vim mode, `"+p` and `"*p` paste text copied in other apps
- A note whose Save As failed showed the new file anyway, and its latest text could stay unsaved
- On see-through windows, tab, session and title text stays readable at lower opacity
- Sliders in menus and plugin cards slid sideways as their value changed
- In Files, breadcrumbs and path completion, symbols on named folders such as apps and images overlapped the folder outline
- Disassembler lists stopped after a few thousand rows, kept an old filter's results after it was cleared in another list, or left the graph or pseudocode on the previous function after a jump
- Disassembler blocks have a close button when pane headers are hidden, and a rename or other edit the database refuses now says why

#### omp & agent chats

- `/clear` did not start a new chat in Claude and Codex chats
- A prompt typed after an agent exited is no longer lost: it waits and is sent once the agent is restarted
- An omp chat keeps your place in the conversation when it sleeps or wakes, and text typed while it wakes no longer disappears briefly
- A hibernated chat could be gone, leaving a bare shell prompt, or fail its first wake with "Retained shell is no longer at its prompt" and start in a new shell
- **Hibernate idle panes** could stop an omp helper or background job that was still working after the chat's last turn failed
- Typing in an omp chat did nothing after a click on an empty part of the window left no control with the keyboard
- Opening Settings › Agents or searching settings could freeze the window while the system looked up microphones and speakers
- Changing Mode or another setting in a chat's Settings menu updates the menu right away, and turning off Settings › Agents › Chat › Context line hides it in omp's composer
- Codex's questions no longer appear twice, and a long question from an omp extension scrolls so its Yes and No stay in view
- Web addresses in chats and Markdown no longer take in full-width punctuation and text after them, and paths with escaped spaces (`My\ Docs/notes.txt`) open from agent chats
- Copilot and Antigravity chats lost startup flags such as `--sandbox` when reopened, and reopening, forking or rewinding an Antigravity chat could reset its model and thinking level
- `/model Gemini Neon (High)` did nothing in an Antigravity chat that had switched to another model or thinking level
- Pictures still loading when the connection to a chat's host dropped stayed blank until you reopened the app
- A chat resumed after the session daemon restarted, or when its pane woke, could show its resume command as its title
- Restoring many panes after a daemon restart could leave early omp chats falling back to plain terminal output
- omp's `/git` view had no room for the changed files in narrow panes; on phones and tablets they sat behind the commit box, unscrollable, and toolbar buttons overlapped
- Text committed by an input method was added to a chat draft instead of replacing the selected text
- Typing right after answering a question could crash an ACP chat when a shorter question was waiting behind it
- The Copied hint after clicking inline code appeared at the edge of the paragraph, often cut off, instead of above the code
- Zooming a **Recorded changes** review or updating message action buttons could stack duplicate icons
- Closing a chat while its agent's adapter was installing could leave that agent failing with "Cannot find module" in every later chat; Restart now reinstalls a missing adapter
- After an update, agent chats could reopen in the previous version of Tern, or not at all, when each version installs to its own folder (such as with Nix)
- With `TERN_CONFIG_DIR` set, installed agent adapters and chat prompt history now live in that folder too
- Antigravity subagent cards no longer stall on a very long log line
- Very long Work Tape timelines could crowd the ruler or freeze Tern, and very deeply nested tool calls could crash an ACP chat; calls past 16 levels now list side by side
- Going back to an earlier prompt could make the agent forget earlier tool results and attachments
- omp in a tmux pane sometimes started in plain text instead of drawing natively
- A thinking level given with `--model` is now matched against the new model's levels
- On the main session, the Agents tray highlighted the first subagent's card instead of its Main tab
- Spotlight totals beside "Worked for" and on a step's line no longer count tokens that held-out results only would have saved
- A long draft with many words marked as misspelled could freeze the window whenever its chat was on screen, also after a restart
- In a long bash command an agent runs, selected text was deselected and indented lines jumped to the left edge once the command passed 32 lines
- A code block indented slightly under a list in a reply lost the lines after its first blank line
- Chats of other programs that call themselves omp offered omp-only actions such as Copy link to chat

#### Tabs

- In a crowded tab bar, selecting a tab at the edge made every tab jump sideways, and scrolling back right after opening a tab left the bar empty for a moment
- Side tabs showed stray dots beside a long computer name
- Muting a tab from a notification banner, a card that needs you or the Notification Center had no Undo
- With side tabs in the Float layout, Restart to update and Send to cloud progress ran over the terminal
- Color, vCPU and RAM were out of line with the other rows of a tab's menu

#### Browser blocks

- Clicking into a web page while editing its address sends typing to the page instead of the address bar
- HTML files and links on a remote host opened the source instead of the page (Android and the web client still show the source)
- A browser in picture in picture could ignore drags on its resize edges
- Reset Font Size (⌘0 on macOS, Ctrl+Shift+Backspace on Windows and Linux) left a pinched browser page zoomed

#### Plugins

- What a plugin or program draws could keep outdated styles after its pane was resized, a row was added, or another pane's styles changed
- Avatar and attachment pictures stayed missing in windows opened after they were sent, and avatars went back to initials when anything else about them changed, such as status
- Text typed in a remote plugin block as the connection dropped could disappear after reconnecting (update the host too)
- A web page in a plugin's block could load again and lose its work when a phone or remote window caught up with its host
- Disabling or reloading a plugin with stylesheets could leave scrolling and toggling slow until Tern restarted
- On long lists, plugin styles could stay out of date after a class or attribute changed, and many rows changing at once could freeze the window when stylesheets had many rules for what is inside a row
- SDK programs on Windows no longer crash reading non-ASCII input into small buffers, and Tern and Rust SDK apps no longer stall sending large messages with very long unbroken words
- Stylesheets with heavily nested or repeated selectors, nested `light-dark()` colors or self-resizing `@container` rules, and content beside a floating element, could freeze or crash Tern

#### Remote

- Disconnecting from a host also forgot it; it now stays saved until you forget it, and reconnects at launch while Reconnect to remote hosts is on
- A pane on a remote host could stay frozen while typing in it still worked; it now reconnects and catches up
- Add remote host could forget a saved host when canceled, take a reconnecting host and its tabs out of the window, or connect to the wrong machine when an earlier address answered late
- Esc on the host key question after an SSH setup closed Add remote host and kept the host; it now refuses the key, as Cancel does
- The native prompt stayed invisible after an SSH connection dropped while a full-screen program ran on the host
- The open host switcher now follows hosts that join or leave the window while it is open
- `tern remote install` wrote a broken service file when a proxy variable or the state folder's path had a line break; on Linux, `--user` now replaces a service pointing to a moved Tern
- A faulty or malicious host, or a crafted saved session, could make Tern use up memory while restoring a terminal or sharing a screen
- Losing a remote host for good took away its terminals' text, and lost programs could look alive or seem unable to start; panes now keep their text and say what was lost
- A prompt sent to a sleeping chat as its remote host was lost went out on its own after a reconnect; it now stays as an unsent draft

#### macOS

- Holding a letter key in a terminal repeats it instead of opening the accent menu (vim's `j`/`k`)
- Replacing an emoji or an accented letter in a text field or editor could delete text before it
- In browser blocks, a page kept sliding after you put your fingers back on the trackpad to catch it, and jumped ahead when you lifted them
- Option+Arrow, word deletion and double-click in text fields, notes, chats and the editor go word by word in Chinese, Japanese and Thai text instead of taking the whole run
- Updating works when Tern was started from the `tern` command in a shell
- WebM and other ffmpeg-decoded videos could fail to open when Tern was launched from the Dock or Finder, even with ffmpeg installed
- Opening Tern from the Dock or Finder could fail with error -600 after a screen block had shown this Mac's screen
- Sign-in and account refresh now use the system web proxy, avoiding a delay when checking for updates on networks that block direct connections
- Remote service logs no longer grow without limit in a second file (for an older service, run `tern remote install --user`, or `sudo tern remote install` for the system one, then the restart command it prints)
- On a Mac whose graphics driver can't run Tern, it stayed in the Dock with no window instead of saying why in a dialog
- After quitting Tern while it was saving its compiled graphics, soon after a first launch or an update, each launch was slower until the next macOS update
- The menu bar icon no longer shows a tooltip, which could get stuck on top of other apps on macOS 27; its menu still starts with what is running
- Control-clicking an image in an omp chat also opened the viewer over the context menu

#### Windows

- Signing in to a site through a popup, such as Sign in with Google, did not finish in browser blocks
- Pinching on a touchpad didn't change the text size (fixed for Windows 11 24H2 and later)
- Tern could freeze when you closed a folder or read-only database another program was writing to, or when the graphics driver reset while a new window was opening
- Running an external formatter could briefly open a console window
- The task manager could show 0% GPU for every process after more programs started using the GPU
- Open in terminal during SSH setup could fail to start in PowerShell
- Programs could miss environment variables whose names started with a non-ASCII character
- Receiving a file dated before 1970 through a terminal file transfer could crash
- With a finger, tapping a terminal or chat message box didn't open the on-screen keyboard, dragging the title bar (also with a pen) didn't move the window, and bottom corners were hard to resize

#### Linux

- Turning the mouse wheel over a browser block scrolls smoothly instead of jumping
- The code editor could crash while composing text with an input method on Wayland
- Tern now starts with CPU rendering when no graphics adapter can run the renderer
- Inside WSL, panes lost the Windows folders on `PATH` and WSL's own variables, so `explorer.exe`, `clip.exe` and other Windows programs were not found

#### iOS & Android

- Scrolling an agent chat, or dragging a plugin's page on a phone while typing in it, put the keyboard away; in plugin pages, a tap off the field still does
- On iPhone and iPad, tapping a text field could show no keyboard in a browser block, and the first tap in a field didn't move the cursor to where you tapped
- Sessions in the phone drawer keep their order when you open a tab, and reopening Tern returns to the session you left even after the computer's Tern restarted or ran `tern focus`
- On iPhone and iPad, Photo Library, Take Photo and Choose Files in a chat's + menu did nothing once the message field had grown under them
- Rename on a host, tab or session raises the keyboard right away and keeps its field in view, as does the draft comment box on narrow screens when the keyboard opens
- With the keyboard open, an extension's prompt in omp could hide its title, its field, the reason your input was refused and Submit
- On iPhone and iPad, pages in browser blocks fill the block at every text size, instead of ending short of its right edge or running past it
- Icons, borders and scrolled Settings text could disappear or glitch on Qualcomm Adreno GPUs, most visibly with anti-aliasing off
- The context share and window hung off the bottom of an omp chat's message box, and holding Pull in a git block opened its menu partly off the screen
- Notebooks opened over another block had no Back button, and going back from Hosts on Android left an accent-colored line down the drawer's edge
- On phones, the question before deleting, discarding, quitting or forgetting something could cut a long name; it now wraps, and scrolls when taller than the screen
- Plugin blocks ignored a hardware keyboard after you tapped them
- Open logs and app state left your session for the connect a computer page; it is now Share logs…, which shares Tern's log without the addresses of links
- On phones, expanding unchanged lines in a chat diff could show the wrong lines or crash after a hunk that only deletes lines
- Server-rendered React pages in a browser block reported a hydration mismatch, such as Next.js's "1 Issue" badge
- On Android 13 and later, the screen jumped when the keyboard opened or closed instead of moving with it
- The button for returning to the latest message on a phone was missing when you scrolled back less than a screen; it is now a small round arrow, without the turn number
- On Android, a key tapped on the key row while the keyboard was composing a word was lost
- In Needs you, notifications no longer cover the Ask Carly bar or open when you tap it, and Carly's answer no longer covers Back, Chat and Done when the sheet is half open
- Programs' messages and finished commands in the phone's Needs You list, and Carly's Run in button, could hide or reorder characters; these now show as markers such as `<U+200B>`
- With Command blocks on, a tap in a terminal on a tablet could press a copy or fold button that wasn't showing

## 1.0.8

### Breaking Changes

- Plugins: `tern.fs.write` and `tern.fs.remove` now return an awaitable; handle errors and follow-up work in `:next`

### Added

- **Find and Replace** in files and notes: click the chevron in the Find box, or press ⌥⌘F while editing on Mac
- **Remote dev servers in your browser**: right-click a remote pane's `localhost` link, or have every click do it in Settings › Hosts › Port forwarding (macOS, Windows and Linux)
- **Post-quantum encryption**: once both devices are updated, recorded remote sessions stay unreadable to future quantum computers
- **Quieter Git changes**: show them only in the gutter, or hide them, in Settings › Files & Editor › Git changes
- **Archives by keyboard**: browse with the arrow keys and open a file with Return; closing it takes you back to the archive
- **Bold words in canvas text**: select words in a text box or label and choose Bold (Clean and Mono looks)
- **Wrapping indent**: align wrapped lines to the left edge or to the line's own indent (Settings › Files & Editor)
- Send a summary of where Tern spends its time to your own URL every 12 hours (Settings › Advanced › Digest endpoint, with Background profiling on)
- Keep a command out of Agents with `--no-agent` on `tern new tab` and `tern split`, or `agent = false` in window plugins

#### Tabs

- **Group side tabs** by session, git remote, directory or status, and sort each group by status or name (Settings › Appearance)

#### Plugins

- Window plugins can react when a setting changes, a pane's program exits or its unread alert changes: `tern.on` with `settings_changed`, `pane_exited` or `pane_alert_changed`
- In git diffs, plugins can color notes and file badges, and quote a line so its note follows it or shows Outdated
- Set `min_tern_version` in `plugin.toml` to tell people which Tern release your plugin needs
- Widgets can bring their own styles, which don't mix when attached hosts run different versions of a plugin

#### omp & agent chats

- **Feedback from a chat**: ask Claude Code or Codex to draft a bug report or suggestion for you to edit and send (off by default, Settings › Agents › MCP servers)
- Collapse a question over the composer to one line to read the reply behind it; your answers are kept
- Programs can keep their pane from hibernating until their next scheduled task, and still show as **done**

### Changed

- Self-hosted cloud: enter your API key once more in Settings › Hosts; Tern now keeps it for that server alone
- Pairing a phone no longer also lets it log in over SSH; for phones you already paired, run `tern remote doctor --host`
- The tab bar's Find button opens the focused block's own find, and closes it when pressed again
- Each tab remembers its own Files pane width
- **Relayout on close** also evens out the remaining blocks when you park or move one

#### Carly

- Her voice follows your preferences in `USER.md`, sticks to one task at a time, and passes on your yes or no instead of answering for you

#### omp & agent chats

- omp's questions rise out of the composer, like approvals, instead of sitting at the end of the chat (needs the latest omp)
- Claude Code's context meter fills toward the point where Claude auto-compacts, once its ACP adapter reports it

### Fixed

- Tern could freeze while a disk, network share or file manager was slow to answer
- Windows could freeze or stutter with a lot open, especially long lists, many animated labels or plugin styles
- Terminals could freeze after a long redraw, or as the pointer moved over an image
- Reconnecting to a remote host or waking its panes could freeze the window
- Closing or switching away from a video or audio file could freeze the window
- With MSAA on, windows could freeze for several seconds as they opened or when you changed its level
- On Linux, Windows and Android, a slow or busy graphics driver could freeze Tern
- On Linux and Android, showing a rare character could freeze the window while Tern searched your fonts
- The Copy shortcut ignored text selected inside full-screen Claude Code and Codex
- Undoing back to the saved text still marked the file unsaved and asked to save it on close
- Find opened an empty scrollback search over files and canvases, and showed buttons that did nothing in scrollback
- Find in selection now keeps the text it searches highlighted
- Space opens and closes Quick Look for the selected file in a Files block
- Going back in a Files block with the keyboard left Forward grayed out
- Ctrl+C in Vim Insert mode copies selected text instead of leaving Insert mode
- A Markdown code block's language menu could run off the window or close as it opened, and left out languages you or your plugins added
- On Linux hosts, `tern remote setup` and `tern remote doctor --host` could use the wrong key file
- Small visual glitches in find boxes, Files block menus and DevTools

#### omp & agent chats

- Long chats could freeze or stutter as you opened, scrolled or switched to them, and with every new message
- With omp's Tool Activity on Concise, calls made together with a file read stayed outside Fold work

#### Tabs

- Holding a modifier to show tab numbers shifted the tabs and their titles

#### Plugins

- `tern plugin test` printed false warnings about malformed open requests

#### macOS

- Process lists showed Tern's ovnfs as a bare version number; run `ovnfs restart` after its next update to see its name

#### iOS & Android

- Find in rendered Markdown could leave the match hidden behind the find bar

## 1.0.7

### Changed

- Plain-text `tern capture --scrollback` uses less memory on long terminal histories without embedded surfaces

### Fixed

- Files show their code again with the minimap on
- List pull requests, List issues and List Actions runs open from a pane on a remote host, once Tern is updated there too
- Terminal file hover previews now recognize scripts without extensions from their shebang, just like the editor
- `ls` aliased to `eza -al` shows the listing table instead of pieces of rows as files
- Hibernating a pane with long scrollback or opening the Clear confirmation on a phone could spike memory usage

#### omp & agent chats

- A chat started as `omp "PROMPT"` no longer gets its first prompt again when it wakes, reopens after a restart, or is forked
- Hibernated omp panes timed out on wake with "The program did not resume" in fish
- Hibernation no longer stops a chat when the pane switched to a shell Tern cannot resume it through
- Running `/fork` from an omp chat in Bash could leave the new pane blank when ble.sh attached from `.bashrc`
- The browser tool could list or open browser blocks in the first Tern window instead of the window containing the omp pane
- A streaming SVG diagram with many unmatched closing tags could make the chat freeze
- Viewing many SVG figures could leave Tern using more memory even after you closed the chat
- Long provider lists in omp's `/model` dropdown now scroll so every provider is reachable
- The cursor no longer flickers when it rests on the outer edge of a chat's scrollbar

#### Tabs

- Dragging the side tabs' edge stuttered with long chats open
- Closing the last window now remembers its position for the next launch

#### Plugins

- Plugin-defined command lenses now work in `tern plugin test` and after `plugins load` in headless Tern

#### Remote

- **Hibernate idle panes** could show the host's old setting after reconnecting

#### macOS

- Icons, SVGs and Mermaid diagrams were blank on Macs with Intel HD Graphics 530

#### Windows

- Windows could reopen across two displays with different scaling after a restart or update

#### iOS & Android

- Plugin panels made for the sidebar never showed on phones; they're now in the drawer, under the sessions

## 1.0.6

### Added

- **Copy working directory**: from the palette, pane menu, your own shortcut, or a click on the directory in the Native prompt
- **Markdown Contents**: jump between headings in Rendered or Source view
- **Find uses**: ⌘/Ctrl-click or F12 on a definition lists where it's used
- **ovnfs checkouts**: review their uncommitted work from Files › Changes
- **Relayout on close**: optionally even out the remaining blocks (Settings › General › Tabs and splits)
- Turn off bold, italic or synthetic italic terminal text in Settings › Appearance › Text

#### iOS & Android

- **Try a demo**: take a guided tour of Tern without a computer or network
- Pull a hidden picture-in-picture block in from the screen edge to bring it back

#### Plugins

- Columns can sit side by side on a computer and stack on a phone, using a `basis` like `"60ch"` in a wrapping row

### Changed

- **Hibernation on by default**: idle omp and ACP chats sleep to save memory (macOS and Linux; Settings › Agents › Hibernate idle panes)
- Renaming a new window's first tab also renames its session and window
- Close block shortcuts also close the tab once it's empty, and the window with its last tab
- A third block now stacks under the right one instead of spanning the bottom
- Scrollbars are easier to see and grab, including in Git diffs
- Many themes show running work in blue or cyan, so it no longer looks like a warning
- Terminal scrollback uses less memory, and Tern takes about 22 MB less disk space
- Browser automation allowlists are stricter and allow only HTTP and HTTPS
- SSH keys marked `no-port-forwarding` now load browser pages from your computer, not through the host

#### iOS & Android

- Scrolling and dragging on Android follow your finger more closely

#### macOS

- Browser blocks parked by scripts use fewer resources

#### omp & agent chats

- Code blocks in Reader and Spine chats show a language icon, with Copy and Run sliding out on hover in Spine

#### Tabs

- Working agents have their own color, and finished ones keep a green check until you view them
- **Show agent activity in tabs** now includes failed agents, every split, and agents with no status text

### Fixed

- On a shared computer, another user could run code as you when you opened a binary in IDA, Ghidra or Binary Ninja
- Git could delete files outside your repository, or misread branch names that start with a dash
- Changing sidebars, bars or panels in one window changed every other window
- Damaged or oversized files could crash or freeze Tern instead of showing an error
- Some encrypted PDFs failed to open
- Declining a commit in SQLite could mark the wrong text or crash
- Unusual terminal output or damaged scrollback could crash Tern
- Stutters and freezes when hovering odd file paths, scrolling long panes or using large task boards
- Pasting a long query into Manual search could freeze Tern; very long searches now return no results
- Some terminal programs received their own color queries back as replies
- The Laravel version prompt ran project code
- Web client screen readers could still find buttons on a sheet page you had left

#### Browser blocks

- Video and animations did unnecessary work on every frame

#### iOS & Android

- Tern could run out of memory on a phone when the computer had many tabs open

#### macOS

- Terminal history could take up double the memory after an update
- Updates and downloads ignored System Settings proxies when Tern was opened from Finder or the Dock
- The Window menu repeated system items each time you switched windows

#### Windows

- omp chats in WSL panes came back empty after an update or restart
- ClearType text used more and more memory over time

#### omp & agent chats

- **Approve and execute** in plan reviews was unreadable in light themes
- Folded thinking steps could briefly expand and jump while new work streamed in
- Clicking a web address in inline code copied it instead of opening it
- On touchscreens, dragging a text selection to a chat's edge didn't scroll it
- Long chats could freeze or stutter
- Text you just typed could briefly disappear while omp was busy
- Very tall or wide screenshots showed as empty previews
- Antigravity's model picker offered thinking levels the model doesn't have
- Antigravity's highest thinking level looked like thinking was off
- Old messages could reappear between folded tool calls after omp compacted a chat
- Small visual glitches in code block corners, hibernated chats and Carly's working glow

#### Plugins

- Overlapping `tern.secrets.set` calls could fail or corrupt a secret when no system keychain was available

#### Remote

- Accounts blocked by the host's login policy could still update its system service
- On a shared host, one stuck session could keep everyone else from connecting
- Closing a remote host's last tab could leave it open in other windows

#### Tabs

- Agent failure, waiting and bell marks could reappear, go missing or hide each other

#### Plugins & SDK

- Plugin blocks from a remote host could stay blank after reconnecting if the plugin was updated meanwhile

## 1.0.5

### Changed

- Scrolling chats, moving over tabs and typing in the command palette use less CPU and GPU
- Remote folders with many subfolders start downloading sooner

#### omp & agent chats

- With a compatible omp, agents that can't be stopped offer Kill instead

#### Linux

- Pasting from a slow app can finish sooner

### Fixed

- Files renamed or moved while open with unsaved edits were saved under their old name
- Notes could lose what you just typed when an update restarted Tern's session daemon
- Updates could end your running programs or leave panes missing
- Text typed offline in a remote chat could disappear if the connection dropped again
- Stopped sessions could start again, and a new window could reconnect to every saved host
- Some data, code, 3D model and Photoshop files could crash Tern when opened
- Some custom CSS themes could crash or freeze Tern, or lose their styles and colors
- The code editor could crash or change the wrong text with multiple cursors, regex search or Vim commands
- Resizing a terminal pane could misplace the cursor, leave stale text or cut off the last lines
- Full-screen terminal programs could go blank when the layout changed or after they quit
- Clicking a file path in a terminal could do nothing, open the wrong file or take focus while you typed
- Git and jj views could crash on non-ASCII file names or leave out parts of a commit
- Notebook HTML outputs could crash or go missing, and Markdown export could overwrite images
- Hidden windows kept using video memory, and fast terminal output could keep using more memory
- Lists could jump to the top or another row while you were reading
- Persian, Arabic and Hebrew text could start on the wrong side, with punctuation out of order
- Settings, status bar cards and diagrams could be cut off or hard to read
- Password fields could reveal their text to accessibility tools
- Remote browser blocks could send Tern's access cookie to a localhost site

#### omp & agent chats

- Approvals could stay hidden after signing in to an agent, or offer a text reply instead of Allow and Deny
- **Hibernate idle panes** could stop an agent's background jobs, or never put some idle chats to sleep
- Prompts queued by plugins could reach a different chat or the shell
- Long chats could scroll into a blank gap or flicker while older messages loaded
- Clicking a file in a tool call could do nothing or miss the lines shown
- Images from an agent on a remote host could stay stuck on their placeholder
- Claude chats could hide Stop while still working
- Codex could treat commands such as `/status` as messages while working
- Antigravity could miss your new question after you edited an earlier prompt

#### Tabs

- Side tabs and Rail could leave out omp's current step

#### Carly

- Carly could show stray dots and blank lines above her answer

#### Plugins & SDK

- Plugins and SDK apps could get the wrong characters from Shift, the numeric keypad or accents
- Plugins could miss finished agents, focus changes and closed panes, or hear of them late
- Go SDK apps could hang or use a full CPU core once their input closed

#### macOS

- Quit in the app menu or the Dock, logging out and shutting down didn't ask about unsaved notebooks and databases
- Browser blocks could stay frozen after the display woke up or the Mac unlocked
- Opening Tern from the Dock during a restart could open every window twice
- On some older Intel Macs with OpenCore Legacy Patcher, Tern could open without a window

#### Windows

- AdGuard could freeze every pane when you connected to a remote host or pasted a few kilobytes
- Git Bash, MSYS2 and Cygwin panes missed Tern's prompt, Tab completion and `ssh` wrapper
- Setting up a Windows host over SSH could hang or stop at login
- The tray icon could disappear until the next launch after an update
- Screen blocks could fail to start with HDR on
- Some variable-refresh displays could flicker after moving a Tern window
- Settings › Hosts wrongly said other devices couldn't connect to this PC

#### Linux

- Animated pages could close Tern on some WebKitGTK versions, and a page's Copy button could do nothing
- Programs in new panes couldn't open windows when Tern started before the desktop at login
- On some systems the desktop pet appeared inside a white rectangle

#### iOS & Android

- Agent notifications could arrive late, linger or repeat
- Menus, file controls and confirmations could be cut off or out of reach on phones
- Run again and Restart shell could type into or end a running program without asking
- Resuming a remote session could take several seconds
- Swiping after selecting terminal text cleared the selection instead of scrolling
- Samsung phones could stay at 60 Hz on 120 Hz displays
- Android dropped multiline pastes that needed confirmation

## 1.0.4

### Added

- **Sound while Tern is in front**: hear an agent in another pane waiting for you or ending its turn (Settings › Agents › Notifications, off by default)

#### macOS

- Settings › Agents › Notifications › Dock badge counts panes with unread requests, finished turns or failed turns, even with system notifications off

#### Plugins

- Text in native UI can be struck through in its own color with the `strike` style

### Changed

- **Lighter on your machine**: scrolling uses less GPU, fast terminal output less CPU, and text and blurred panels less video memory
- **Easier-to-read chat tables**: cells are padded, and wide tables scroll sideways instead of squeezing long text

### Fixed

- Long output could flash, go blank or fade back in while you resized its pane
- On a busy computer, Tern could give up on its session daemon before it had started
- Links in scrollback could open the wrong address after resizing the window
- Files or text dropped onto Tern were sometimes ignored
- File paths with spaces could not be opened from terminal output, or from agent chats when quoted or in inline code
- The editor could freeze when pasting over a selection, crash on deeply nested YAML, or highlight the wrong part of a line
- Long file paths ran past the edge of tooltips
- M4A audio could not replay or loop after reaching the end
- Notifications could stay on screen after you had seen their pane, or show a box in place of the session's icon
- Processes showed an error instead of the list in some languages, or when a name or filter contained `%`
- tmux panes could open blank or lose their directory and status line without a UTF-8 locale
- Search command views could show missing results or wrong counts
- Usage widgets could lack provider logos or wrongly say that omp isn't installed
- AltGr+N in Files opened New File instead of typing its character
- After an update, a window could show new blank shells and chats in place of the ones still running
- Additional windows could show you as signed out of Stencil and refuse to sign in
- Parts of Tern were still in English in Simplified Chinese

#### omp & agent chats

- Idle chats could end at a shell prompt instead of going to sleep, lose a renewed login, or fail to wake
- Reopened or reattached chats could come back blank, or accept typing without sending it
- Long permission choices could push the selected button off screen
- Approvals didn't say which subagent asked
- Antigravity: approvals could get stuck open, and editing an earlier prompt lost the agent's context
- Antigravity: pictures were missing, and subagents' commands showed wrong results or appeared in the main chat
- Subagents' thoughts showed as replies, and "Worked for" folds could split in two
- Quitting omp could leave stray text at the shell prompt
- Bash command previews could bounce up and down
- Clicking the path of a file omp was still reading could say "File not found"
- Usage limits could stay on the previous account after you switched accounts

#### Remote

- Slow or dropped connections could blank a chat or bring back a terminal's old scrollback
- Linux hosts: one program running out of memory could drop every connection (existing hosts need `OOMPolicy=continue` in `tern-remote.service`)
- Logging in to a host could ask the wrong hardware key to sign, ignoring `IdentitiesOnly` in `~/.ssh/config`
- A key that didn't sign in time, such as an untouched hardware key, was reported as the host not answering

#### Tabs

- Long tab titles spilled over the terminal while you dragged a side tab

#### Browser blocks

- The profile menu showed full paths and duplicate repositories on remote Windows computers

#### Plugins

- SDKs: several keys and modifiers were missed or misread, including keypad Enter, Backspace, F3, F13-F20 and Alt+Escape
- The TypeScript SDK's list of known terminal features omitted image annotation
- Language server queries could occasionally fail although the server had answered

#### macOS

- Tern could stay frozen after the display slept and woke
- Clicking the Tern icon could fail to open a window after starting Tern from the command line
- Tern could crash soon after its first launch on M4 Macs running macOS 15.2
- Browser blocks playing in a hidden window could use gigabytes of memory

#### Windows

- Codex CLI and some other programs did not show images in WSL panes
- `ssh` from nushell could fail with "missing or unsuitable terminal: xterm-kitty"

#### Linux

- Wayland: files opened with `tern open` could leave the Tern window in the background
- Wayland: screen blocks could ask for permission to share the screen again after an update
- NixOS: tabs with a CPU or memory limit could fail to open
- WSLg: the mouse wheel scrolled too slowly

#### iOS & Android

- The file toolbar blocked taps on a video's playback controls on phones
- Videos could go silent after seeking or restarting on some Android phones
- The SSH public key in Add host could run off the screen

## 1.0.3

### Added

- **Terminal backgrounds**: put an image, GIF, video or slideshow behind shells and agent chats (Settings › Appearance › Background)
- **Command blocks**: lines separate your shell commands; point at one to copy or fold its output (Settings › Terminal › Command blocks, off by default)
- **Saved hosts in Switch host…**: pick one that isn't connected to connect to it
- AI usage cards warn when you will hit a limit before it resets
- Files: ⌦ moves files to the Trash and ⇧⌦ deletes them for good (Delete and Shift+Delete on Windows and Linux)
- `tern agents wait --until idle,waiting_input` also returns when an agent needs your input
- `tern events --filter status_changed` follows the state of every pane

#### omp & agent chats

- **Agent Inspector**: a column beside an omp chat to search, filter and open its agents (Settings › Appearance › Programs, off by default)
- **What's new in your agents**: after Claude Code, Codex, Copilot, Antigravity or Mistral Vibe updates, a new chat shows what changed; `/changelog` brings it back
- Usage widgets also show limits from agent chats and from omp on connected hosts

#### Tabs

- **Tear-off tabs**: drag a tab out of the window to open it in a new one, its programs still running
- Drag a side tab onto another session on the same machine to move it there
- Start a session with ⇧⌘N (Ctrl+Shift+F9 on Windows and Linux)
- ⌃Tab and ⌃⇧Tab can switch tabs (Settings › Keyboard)

#### Windows

- Choose whether right-click in a terminal pastes or opens the menu (Settings › General › Selection)

#### iOS & Android

- Rename hosts from the Hosts list, without reconnecting

#### Plugins

- **Git reviews**: plugins can read what a review shows (`cx.git:review`) and add notes to its lines and files (`cx.git:annotate`)
- Commands can apply only in git or file blocks (`block = "git"` or `"file"`)
- One plugin can mix `view` blocks and native UI

### Changed

- Side tabs: the Files pane switches between Files, Changes and Branches & tags in one click
- Fetch, Pull and Push show a spinner while they run
- Code in commit messages shows as chips
- More of Tern is translated into Turkish
- Font pickers on Windows and Linux show font names in Tern's language

#### Windows

- Chinese characters missing from your font take the Chinese, Japanese or Korean form that matches Tern's language

#### Plugins

- In `keys` hints, `cmd` shows Ctrl on Windows and Linux; use `meta` for the Windows or Super key

### Fixed

- Files: confirming a delete after the pane moved to another host deleted the files at those paths on the new host
- Tern could freeze on large text in terminals, or crash while you filtered Processes
- A program's style sheet could make Tern read local files or run out of memory
- Parts of the window could stay blank or garbled after sleep
- Full-screen programs could stay half blank after a tiling window manager resized Tern in the background
- Terminal apps could keep unreadable colors after you switched between light and dark windows
- Images in some terminal apps came out blank
- Hindi, Bengali, Tamil, Telugu, Kannada, Malayalam, Khmer and Burmese text in terminals was uneven or overlapped
- Programs resumed after a restart were lost when their folder, such as a network drive, mounted late
- Closing one of several windows could leave its programs running, or stop update checks and sign-in until a restart
- Edit predictions never appeared on their own after a typing pause
- Git reviews could hide the line under the cursor, and git blocks could show a branch's old upstream
- Git output could show escaped file names or link to the wrong file
- Git aliases such as `git st` now open the same views as the full command
- `eza` listings could show wrong dates or plain output with options such as `-s=age`
- Links like `#401` in GitHub blocks failed when the number was a pull request
- Copy and Select All did nothing in the right-click menu of a file preview
- Links in parentheses could include the closing `)` and the text after it
- Marks and the selection in rendered Markdown could drift when an image loaded
- Nix strings with escapes could miscolor the code after them
- Buttons in widget cards dragged the window in the Dock layout
- Menus and tooltips could show Mac keys on Windows and Linux, or ignore shortcuts you changed
- Some dates and Chinese text showed in English, a Polish label was wrong, and Greek ω showed as Ω
- Turkish searches missed words with İ or ı in the other case

#### omp & agent chats

- Clicking a "Worked for …" line right under your message could rewind the chat
- Opening a fold at the end of a chat pushed its heading out of view
- Opening a subagent with ⏎ left the keyboard dead until a click
- Claude's background commands left the running-jobs pill while still running
- OpenCode chats opened from another folder failed to resume
- Lists in omp's code review and git view could leave the pane mostly empty or run past its edge
- Long `ask` notes, sign-in codes and request metrics could be covered or cut off

#### Tabs

- Changing a tab's vCPU or RAM limit restarted its agent chat instead of resuming it
- Moving a tab into the empty session you were in left the window blank
- Next and Previous tab across sessions could skip around the sidebar's order with remote hosts attached

#### Remote

- Hosts reached through the relay could become unreachable until `tern remote serve` restarted
- Send did nothing in a chat while Tern was reconnecting; the message now goes once the host is back
- New sessions on a remote host could vanish on reconnect
- Updating a host could reinstall a build it already had

#### macOS

- Text thickness settings skipped code in agent chats, GitHub blocks, notebooks and Markdown files
- An older Tern could show up in Open With after an update

#### Windows

- Git file pickers were empty in the home folder of a Linux or macOS host
- Agent chats restored in a Command Prompt pane exited with no output
- Processes, tab titles and restored sessions could miss programs started as `name.exe`

#### Linux

- One program running out of memory closed every tab (needs systemd 253 or later)
- Tern could crash while quitting
- Keys could get stuck repeating with input methods such as fcitx5 on Wayland
- Git marks in Files could stay out of date
- The GPU widget could show 0% while an NVIDIA GPU was busy
- Files trashed from a Btrfs subvolume in your home folder now go to the home Trash when they can be copied exactly
- Notifications could show a generic icon, and some `zenity` questions lost their text

#### iOS & Android

- Reopening Tern showed the computer's tab instead of the one you left
- Tern frees more memory when the phone runs short, so the system closes it less often
- Tapping Other in an omp question hid the keyboard instead of letting you type
- Typing in a chat could repeat a word, and on Android `/` and `@` suggestions didn't update as you typed
- On iPhone and iPad, the caret could land inside a reference in the message box
- Scrolling is much smoother on devices with slower graphics, and so is Android's Back
- Tapping a terminal on Xiaomi phones opened the Secure Keyboard instead of your own
- The window could stay black after you returned to Tern on devices with a Mali-G52 GPU

#### Plugins

- Reloading or turning off a plugin could crash Tern
- Confirmations left out their message, and wallpapers flashed
- `cx.git` gave no answers while a `tern.timer` ran
- The + button and an agent's git chip ignored plugins that replace New tab or Review changes
- `luau-lsp` rejected the definitions from `tern plugin types`
- SDKs: programs could miss modified keys in tmux, Escape or pastes, and cut-off clipboard data blocked all input

## 1.0.2

### Breaking Changes

- `tern ls` lists parked blocks under their session (`parked` in `--json`) instead of in no tab (`detached`)

#### omp & agent chats

- `vibe` is now the built-in Mistral Vibe agent: rename a custom agent with that id before updating (Settings › Agents › Custom agents)

### Added

- **Focus follows mouse**: point at a pane to focus it (Settings › General › Focus follows mouse)
- **Virtual display**: use a remote GNOME or KDE Wayland desktop whose monitors are off (pick Virtual display in its screen block)
- **Rendered Markdown diffs**: the eye button in a Markdown diff shows it rendered, with changes marked or side by side
- **Agents from a shell**: `tern agents` lists your agents, prints a conversation (`transcript`) or waits until one is idle (`wait`)
- `tern park` and `tern unpark` park a block from a shell and bring it back in its own tab
- Choose which math delimiters become formulas in notes and Markdown files (Settings › Files & Editor)
- Language support for Typst (tinymist) and C++ module files such as `.cppm` and `.ixx`
- Tern finds language servers that Zed's extensions downloaded

#### omp & agent chats

- **Fold finished work**: finished work shrinks to its "Worked for …" line; click it for the steps (Settings › Agents › Chat, off by default)
- **Mistral Vibe**: type `vibe` in a Tern shell or pick it in the palette to chat with it in Tern
- Drop or paste audio, video and PDF files into agent chats
- Switch between GPT-Live and Grok Voice during an omp `/live` call

#### Tabs

- **Agent activity in tabs**: side tabs and Rail can show what an agent is doing (Settings › Appearance › Show agent activity in tabs)

#### Windows

- Text on solid backgrounds can use ClearType, for sharper small type

#### Plugins

- **Floating panels**: window plugins can keep a panel floating over your panes (`overlay.panel`)
- **Git block actions**: add toolbar buttons and menu items for changed files and picked lines (`tern.git`)
- **Plugin tests**: `tern plugin test DIR` runs a plugin's scenarios in a headless Tern, apart from your own plugins
- Window plugins can use Carly's host tools (`tern.tools`) once you approve them in Settings › Plugins
- Window plugins can ask language servers for definitions, references and hover text (`lsp` permission)
- Commands can belong to one of a plugin's blocks, with keys that work only there (change them in Settings › Keyboard)
- Set a split's exact share (`cx.layout:set_ratio`) and hear when splits resize (`split_resized`) or a tab zooms (`zoom_changed`)
- `cx.session:layout` gives each pane's `kind`, and `cx.agents:list()` each omp agent's session file (`omp_session_file`)
- `cx.agents:try_ask` tells whether a prompt was accepted, queued or refused, and `cx.agents:list()` gives each local agent pane's `pid`
- Diffs in plugin views can have clickable lines
- Pickers on phones can preview a row before you confirm it

### Changed

- **Pull request diffs** work like the git block: comments sit under their lines, unchanged lines expand and large files open at once
- Pull requests and the git block share one setting for side by side and line wrapping
- Tern uses less memory and is faster with text and long lists
- Language servers stay on for 60 seconds after their last file closes (Settings › Files & Editor › Language Servers (LSP) › Idle timeout)
- Copy stays in reach as you scroll long code blocks, and right-clicking Markdown highlights the block it will copy
- Find and Replace All are much faster in large SQLite tables

#### omp & agent chats

- **Floating console**: omp's interactive commands open in a terminal over the chat, which stays readable behind it
- **Recorded changes** shows every file's diff in one scroll, with the file list in a drawer; V marks a file reviewed and moves to the next
- Inference pills show a thinking face and the tag's note, and also appear for tags in inline code

#### Plugins

- The Rust, Python, TypeScript and Go SDKs are released with Tern and carry its version

### Fixed

- Switching panes or tabs could stutter with long agent chats or many agents
- GitHub blocks could crash Tern, sometimes at every launch, on certain mentions, checks or issue references after non-Latin text
- Tern could crash while recovering from a lost Vulkan graphics device
- Tern could stutter on Windows and Linux laptops with two GPUs; Automatic now picks the discrete one when it drives a display
- Tern could open an extra, empty window at launch
- Sound in screen tabs could crackle or cut out on a busy computer, or at pauses when the other one runs Windows
- Resuming omp and other programs after a restart could fail in zsh with powerlevel10k's instant prompt
- Workspaces with many images could disconnect over and over on a slow link
- Files dragged from the Files sidebar could be added twice to a Markdown document or a chat in another window
- Diffs in pull requests, chats and Markdown could miss syntax colors and show wrong line numbers side by side
- Copying from a diff in a chat or Markdown also copied line numbers and + and − signs
- Long file names could cover a pull request's review controls, and code could show through its headers in translucent windows
- Clicking a quoted file path with spaces in a terminal could fail to open the file
- Thai and Lao text in terminals could lose spaces or have its vowels clipped
- Command lenses for `jj` showed raw output when it paged through `less` or `delta` (needs `jj` 0.41 or later)
- Esc to cancel a drag or close the widget editor also reached the terminal or agent behind it
- Return did nothing when Tern asked to close a browser, video or audio block
- A split pane's drag grip flickered and took clicks meant for the terminal's first line
- Parked pane cards and the auto-hidden sidebar could cover the bottom widget bar
- Usage widgets disappeared when a provider's usage couldn't be read; they now keep the last reading, dimmed, for up to a day
- The OpenCode Go usage widget now shows OpenCode's logo
- Settings could jump back to the option you had just changed when you scrolled
- On touch screens, tapping Latest right after a flick could keep scrolling up
- Editor hover tooltips could hide behind a floating file card
- Undoing many large pastes in the editor could keep using memory
- PDFs with older or missing Chinese, Japanese or Korean fonts could show blank or badly spaced text
- Word documents could drop Chinese and Japanese text with reading aids, and Word, ODT and EPUB files could show stray asterisks
- PLY 3D models with 16-bit colors looked washed out
- Disassembly with Binary Ninja could not open binaries or show operands as enumerations

#### omp & agent chats

- Picking another session while one was loading could show the wrong conversation or send your message to the wrong session
- Agent chats over ACP could stop answering when the agent used the pane's terminal
- Antigravity chats showed raw tool names and wrong subagent states, and could start on the default model instead of yours
- A prompt given at launch, such as with `agy -i`, could run before your model, thinking level or mode applied
- Claude Code chats showed N/A instead of your 5-hour and weekly usage
- SVG drawings could flicker while streaming in, or hide the rest of the reply when their code block was left open
- With Fold thinking on, omp's thoughts could show twice
- Show output and Earlier in this pane, in the Last command card, could land in the wrong place in a long omp chat
- Long names ran over the list in omp's `/model` picker, and icons and search highlights were misplaced in plan review and omp's settings

#### Tabs

- With Float and side tabs, the terminal could shift as you typed, the toolbar overlap the session name and full screen leave an empty strip
- A disconnected host with a long name pushed its Retry button out of the side tab list

#### Carly

- Carly's chat bubbles and glow, and the Fix it button, lost their colors: your messages were white on white in light mode

#### macOS

- Terminals could lose access to external drives when another device updated Tern on this Mac
- Menu shortcuts set in System Settings and macOS's window tiling keys did nothing while a terminal was focused

#### Windows

- Antigravity, Claude, Codex and Copilot chats broke when Tern restarted or updated; they now resume
- Gradients and some borders were drawn wrong on Windows 10 without a graphics card
- Panes left a dark wedge in the window's square bottom corners on Windows 10
- Carly could not find omp when it was only on your `PATH`, such as with Scoop's bun

#### Linux

- Tern could hold on to unused memory, up to hundreds of megabytes, after its first launch or an update
- Browser blocks played web audio and video without sound
- Tern launched from the GNOME dock showed up as a second icon
- On Wayland, a large window could reopen partly off-screen

#### iOS & Android

- Turning a phone sideways could blank the image, diagram or 3D model you were viewing
- Some Android phones stayed at 60 Hz with Settings › Advanced › Rendering › Frame rate set to Display or 120
- Changing the size beside Settings › Appearance › Font or UI font also opened the font chooser
- Model pickers could lose their action buttons on phones

#### Plugins

- Escape did not close a plugin's popover, menu or modal while a terminal had focus
- A plugin's content could draw over a dialog above it and take its clicks
- Pictures in a plugin's document showed as text and could not be opened large
- Items dragged out of a scrolling list disappeared at its edge, and long lists could show blank rows after a jump
- `cx.agents:interrupt` cleared your omp draft and left omp working; it now stops the turn and keeps the draft
- `cx.layout:resize` could move a divider by the wrong number of cells in nested splits or repeated calls
- `tern.timer` in a window plugin could fire late, waiting for something else to happen
- Files › Open With did not show a plugin's own icon
- After a timeout, the Rust and Python SDKs could report images from an earlier query

## 1.0.1

### Breaking Changes

#### Plugins

- The SDK moved to `sdk/` in stencil-hq/tern (stencil-hq/tern-sdk is archived): install examples from `github.com/stencil-hq/tern/sdk/plugins/examples/…` and import Go from `github.com/stencil-hq/tern/sdk/go/tern`

### Added

- **GitHub blocks**: github.com links and the palette open pull requests, issues and Actions runs in Tern to review, merge, comment or re-run; ⌥-click opens the browser (needs `gh`)
- **Session films**: turn a `tern record` session into a video with `tern film DIR` or a Lua script, and preview or export it in the DevTools Recorder; recordings can show private terminal output
- Markdown links with a program's own scheme, such as omp extension links, now open in that program instead of doing nothing
- `tern remote serve --no-stun --no-portmap` keeps a host from contacting public STUN servers or asking the router to forward a port

#### omp & agent chats

- Right-click a running agent card to stop it (hold to kill) or switch its model; Ctrl/⌘- or Shift-click to act on several running or queued agents at once
- Drag a crop handle in the image annotator past the picture to add white space around it

#### Tabs

- Double-click a tab in the tab bar, Rail or vertical tab list to rename it

#### Windows

- Command lenses for `git status`, `git log`, `ls` and plugins now work in terminals

#### Plugins

- Plugins can ship SVG icons in `plugin.toml` to replace the puzzle piece in the palette, block chooser, widget bar and status card
- Bar charts can group or stack several series, and bar, line and area charts can use a logarithmic axis
- Widget cards can show a draggable slider on a row, such as a player's volume
- Settings › Keyboard lists plugin commands by name under their group, with an optional `description` from `tern.command`
- Go SDK: wrap long transcripts in `tern.Memo` to keep typing in an editor below them responsive
- Rust and TypeScript SDKs: editors take `highlight`, `nowrap`, `topline`, `followCursor`, `gutter` and `virt` for code views with line numbers, inlay hints and their own scrolling

### Changed

- Tern follows your system's light or dark appearance until you pick Light or Dark in Settings › Appearance
- With Settings › General › New tabs start in set to Current directory, a new tab in an emptied session opens in its last terminal's folder
- Quick terminal sessions never hibernate, even with Settings › Agents › Hibernate idle panes on

#### Plugins

- `tern plugin install github.com/OWNER/REPO/PATH` downloads only that folder, not the whole repository

### Fixed

- Tern could crash with OpenGL on Wayland, closing all its windows
- Chats and terminals could stop showing new output until restart while other programs ran outside the window's tabs
- Remote hosts could reconnect slowly after waking Tern, retry an address they no longer used, or stay on the relay instead of connecting directly
- Hosts serving remote windows kept using more memory as panes closed over a long session
- Scrolling or animating views with finely detailed vector graphics could stutter
- Split animations could stutter when a widened pane had long scrollback
- At display scales like 135%, a pane could blur and shift whenever a rolling number such as omp's turn timer changed
- Stepping back through regex find matches could freeze Tern in large files
- Editing files with very long lines, like minified code, could lag while a language server ran
- Sending large files to a remote `kitten transfer` used far more CPU than needed
- `tern web serve` could stop accepting browsers while a slow client was sending a request
- Opening a file from the file manager could open an extra window with a shell on Linux, or a second tab for an already open file
- Browser blocks garbled local HTML and text files that don't declare an encoding, such as `Â·` for `·`
- The notification bell could keep counting a program's request after it stopped waiting for input
- The Git graph could miss uncommitted changes in linked worktrees (always past 16) or keep showing undone ones
- Find References and Go to Definition didn't tell apart same-named files in different folders, such as `lib.rs`
- F13–F20 did nothing in terminal programs
- Nushell 0.116 and later warned about duplicate keybinding names every time it started
- Labels cut short with … could clip the bottoms of letters such as g, p and q
- The first column of a Markdown table could show through a dialog or sheet over the conversation
- Command toolbars on terminal blocks could turn dark in light glass windows
- A lens's Raw view could wrap the last column of full-width output, such as `bat` frames

#### omp & agent chats

- Typing into a sleeping omp chat could land in the draft editor once it woke instead of the composer
- Streaming replies and thoughts could vanish while a picker such as `/switch` was open
- Choosing a folder from the composer bar didn't move agent chats or sleeping chats to it
- Sending a message to a working Antigravity chat stopped the turn, its subagents and background tasks instead of steering it
- Pasted images showed as a count instead of thumbnails after you sent or steered
- With Settings › Appearance › Agents tray off, agent cards could still show and take the keyboard while another device had the tray on
- New Codex, Claude Code and other agent chats showed omp's logo on the Reader welcome screen
- Work Tape's + zoom button moved out from under the pointer after the first click
- Dragging the image annotator's crop box jumped around and slid the picture out from under your drawing

#### macOS

- Tern could crash seconds after launch on some Macs running macOS 15
- Tern could freeze the screen on Macs with older AMD graphics using OpenCore Legacy Patcher
- Picking an accent from the press-and-hold menu (é, ñ, ü) also typed the base letter, as in eé
- Control shortcuts such as Ctrl+A did nothing in the terminal while a Korean syllable was still being composed

#### Windows

- Terminal panes could fail to start over some environment variables, or when commands like `npm` or `python3.12` resolved to the wrong file on `PATH`
- With `cmd.exe` as the shell, `tern new` and `tern split` could split arguments at spaces or run text after `&` as a command
- The mouse wheel could stop scrolling an omp chat unless you held Shift
- Moving the caret or switching clauses during IME composition could leave its highlight or caret stuck
- Small text could look blurry, especially at fractional display scales

#### iOS & Android

- Tern could crash seconds after opening on Android phones with ARM Mali graphics, such as the Pixel 8 Pro
- On foldable phones, unfolding after launching on the cover screen could switch to desktop layout instead of phone mode
- The keyboard could close when opening `/resume`, `/switch` or other searchable pickers, changing search scope, stepping through matches or toggling Amend
- Tapping a search icon, field padding, Find or a form field could miss the input or type into the terminal, and one-time codes didn't bring up the keyboard
- The keyboard could cover the active field in a sheet or the notebook cell you were editing
- In omp chats, tapping text in **Select text** closed it, and closing it from outside could take two taps
- On phones, tapping near the top of a pane could open its menu, and a parked pane could cover the editor's shortcut keys

#### Plugins

- Settings › Keyboard marked plugin shortcuts as edited, and Reset didn't restore a plugin's keys
- Annotation badges on the same line covered each other, leaving only the top one readable and clickable
- Large pickers in plugin blocks could show placeholder rows that never loaded
- Settings › Plugins labeled plugins on remote hosts as “At client”
- With kitty key event reporting on, Rust, Python and TypeScript SDK apps could treat a key release as a second press
- Go SDK: programs slowed down receiving very large pastes
- TypeScript SDK: after a `session.blobs()` query failed to send, the next one could hang or return the wrong blob IDs
- Stylesheets using `:has()` before a `~` sibling selector could make Tern lag on every change inside the matched element
- Canvas plugins couldn't apply drag reorders or drops because the action didn't say which item moved

## 1.0.0

### Added

- **One-command install**: install Tern from Terminal on macOS and Linux or PowerShell on Windows
- **Startup recovery**: if Tern crashes twice on launch, you can restore your sessions or go back to the previous version

### Changed

- **No more waitlist**: anyone can install Tern and update it on their computer or a remote host without a Stencil account
- The Files pane keeps the folder icon in view and fits more of the current path below it
- When you scroll back, chat messages stay readable longer before gently blurring behind the status and tasks above the composer

### Fixed

- Large workspaces could freeze when switching tabs, closing panes, reconnecting to hosts, or changing the font, zoom or theme
- Copying or pasting could freeze Tern if another app stopped responding
- Task Manager and large boards could fail to open on busy computers
- Plugins could slow down Tern or use too much memory when many panes were active
- Chinese characters could disappear from math formulas on macOS, and formulas with Chinese or Korean text could crash Tern on Windows
- On Windows and Linux, animations could stall when the graphics card was busy

#### omp & agent chats

- After switching agents in omp, typing could lose the first character and pressing ←← on an empty draft could fail to reopen the agents tray
- Switching agents could briefly show older messages before jumping to the latest reply
- Messages could lag behind the composer when splitting a chat pane
- Scrolling back through long chats could stutter

#### macOS

- With the Solid window material, Tern could keep your Mac warm even when idle
- Scrolling could stutter on high-refresh displays, and moving a window between displays could freeze Tern
- Tern could stall the first time it showed glass effects after an update
- An open dialog could prevent Tern from quitting or restarting to update

#### Linux

- Tern could crash when opening or closing a window on Wayland, especially on Hyprland
- With Renderer set to Automatic, Tern now tries another driver after a graphics crash, then X11 if both Wayland drivers fail
- Windows could open slowly on Wayland or with software rendering, which could also make resizing lag

## 0.9.61

### Added

- **Pane hibernation** (experimental, off by default): with Settings › Agents › Hibernate idle panes on, idle panes sleep to free memory, turn grey and wake on input; `tern hibernate`/`tern wake`
- **Go back a version**: after an update, Settings › General › Updates and the palette can reinstall the version it replaced
- **Semantic highlighting**: with a language server running, editors color types, calls, fields and constants as the server resolves them; turn it off in Settings › Files & Editor
- **Fast-forward the default branch**: Settings › Git keeps your default branch current after each auto-fetch while it has no commits of its own; uncommitted changes are never touched
- **Reports from the command line**: `tern report issue|feature|performance` sends feedback, with an optional `--screenshot`
- Report issue and Feature request can attach an image file, and dragging over the preview blacks out private details
- Reviews can comment on a whole file, images and binaries included
- Copy pane ID in a block's right-click menu and the palette
- AI usage widgets show the omp pass's 5-hour and weekly limits, and usage cards name your Claude and Stencil plans

#### iOS & Android

- **Customizable key row**: add Paste, Enter and Hide keyboard above the keyboard, and reorder keys in Settings › Keyboard › Key row
- On iOS, pick several photos at once; they attach in the order you picked them

#### Plugins

- Widget cards can show bar and spark charts, meters, section headings and tabs
- Plugins can read a chat selection and mark passages with highlights, underlines and clickable badges
- A plugin's window half can message its host half on any connected host and get replies
- Events carry `client` (Mac window, web tab or iPhone app), and sliders with `input = true` report while dragging

#### Carly

- Carly and plugins can open Report issue or Feature request pre-filled, or send it when you ask

#### omp & agent chats

- Running commands show above the composer with their elapsed time, background ones until they finish
- Chats show the plan limits the agent reports, and pasted images show a thumbnail and size
- Finished replies offer Copy and show output speed and finish time, with cache use and time to first output on hover
- Antigravity chats start on the model in its settings, add a settings button for Planner and Worker, and list skill commands once

#### Tabs

- **Broadcast input**: ⌃⌘B (Ctrl+Alt+Shift+Y) types into every terminal in the tab at once; switching tabs ends it

#### Browser blocks

- **Find on page**: ⌘F (Ctrl+F on PC) searches a browser block, with next, previous and a match count
- Drag tabs between browser blocks; their history comes along when both share website data

#### Remote

- Messages typed while a remote host is unreachable stay in the composer marked unsent, and go out once it's back

### Changed

- Scrolling long lists, documents and transcripts takes far less CPU, large documents open faster, and Tern uses less memory
- Moving a picture-in-picture pane takes far less GPU
- Command output in chats and plugin blocks shows at most two blank lines in a row
- The Files pane marks changes inside nested git checkouts
- `settings.json` keeps only your preferences; widths and other view state live in `state.json`, so a dotfiles repo stops changing when you resize things

#### omp & agent chats

- Checked options in ask forms stay at full ink instead of dimming and striking through
- Replies that stream in while a picker or sheet is open show right away

#### macOS

- Memory no longer spikes by about 200 MB while Tern opens

#### Linux

- Tern opens faster

#### iOS & Android

- In Files blocks, a tap opens a folder or previews a file, on phones in a half under the list

#### Tabs

- Locking a session protects the tabs and blocks already open; new ones can still be closed

#### Plugins

- UI entries may hold up to 1 MiB of source (was 256 KiB)

### Fixed

- Tern could freeze for seconds with long chats, large images, many busy terminals, on tab switches or every 30 seconds
- The active tab highlight could crawl in slow motion, and opening the Files pane jerked the tabs
- Rotated icons looked blurry, rounded borders had a dark fringe, and text sliding into place looked soft
- PDFs saved from Chrome lost most of their text
- Transparent SVGs drawn for the other appearance, such as charts with dark labels, were unreadable
- CJK text showed as codes in math formulas, and as boxes in SVG figures in the web client
- Wiki links only found notes next to the file instead of anywhere in the vault or repository
- Hovering a manifest, lockfile or ignore file in Files could show a blank preview, and Pkl files opened as Python pickles
- Script timers in `package.json` stayed at 0s
- Scrolling a file could stall while edits arrived, or stop short of an inline diff's last lines
- Vim mode ignored shifted commands such as `I`, `A` and `C`
- Closing a diagram's source left the block selected and could reopen it
- In the Git panel, History showed through the diff in translucent windows, Unstaged lacked Stage all, and changed submodules showed a permission error
- Reopen Window left out windows open only on another device
- Picture-in-picture terminals couldn't be resized from their edges
- In Dock layout, the Settings close button could ignore clicks
- In shell blocks, selections across a command and its output didn't fully highlight or copy, and Shift+Left/Right typed letters at the prompt
- With bash and ble.sh, prompt hooks showed up as commands
- Programs in shrinking split panes reflowed on every frame of the animation
- ⌘⌫, ⌘⌦, ⌥⌫ and ⌥⌦ (Ctrl+Backspace and Ctrl+Delete on PC) didn't delete by line or word in plugin fields
- AI usage widgets missed the monthly limit, drew provider logos too large, and froze their reset countdown without a Clock widget
- Settings › General › Updates described the Off state while its switches were on
- Performance reports on Linux and Windows counted normal 60 Hz frames as dropped
- Empty sessions you keep could vanish after you quit Tern
- A chat or program whose folder was missing at restore, such as an unmounted drive, started elsewhere or was lost; it now waits for the folder
- A window showing only other computers' sessions gained a new session on this one at every restart

#### Linux

- Animations ran at about 58 fps instead of 60 on X11, and fully covered windows kept drawing
- On Wayland, screen sharing stalled after a saved permission vanished, fcitx5 didn't work in browser fields, and Tern could fail to reopen maximized
- Restart to update took Tern out of a Hyprland scratchpad such as Omarchy's drop-down
- Tern could freeze for seconds on software Vulkan (llvmpipe), or while OpenGL compiled effects the first time
- With many panes on NVIDIA GPUs, Tern could stall and use gigabytes of video memory
- Closing Tern left its launch unit running with your sessions inside

#### iOS & Android

- Tern could crash on iPhone and iPad when dictating or picking a keyboard suggestion after the text changed
- Tern could run out of memory and close with many sessions, several hosts or image-heavy chats
- Swiping over a Files block dragged items away instead of scrolling
- The tab drawer on Android phones could stall and animate choppily
- Dictation stopped early in omp's question answers and notes
- Tapping omp's Console didn't raise the keyboard, so a sudo prompt couldn't be answered
- The sidebar could open scrolled away from the session you picked
- A pane's Files tile showed a whole Windows path instead of the folder name
- H.264 videos didn't play on Android

#### Windows

- On Direct3D 11, Tern could stay hidden for up to half a minute after an update, freeze briefly while redrawing, and draw `filter: crt()` pages such as omp's /wrapped blank
- Tern stopped responding for several seconds while installing an update
- With Vulkan or OpenGL, Glass and Clear materials drew light grey in dark themes
- Videos flickered with black or corrupted frames
- Files could open the wrong folder, or fail to list WSL folders from fish or omp
- Right-click stopped pasting into terminals, including WSL and Codex CLI
- Ctrl+wheel in the code editor jumped several zoom steps per notch
- Markdown links to files on a drive had no file icon
- The Ghidra disassembly backend fell back to Static without Developer Mode
- The session daemon could lock out every window, the tray and `tern` commands, offering to replace “an older Tern” that wasn't
- App sounds such as Clawdi's purrs crackled

#### Remote

- The status bar showed no Git branch for remote terminals
- Browser blocks on remote hosts couldn't open WebSockets, so dev servers' live reload never worked
- Browser automation in remote panes answered `no_window` after a reconnect
- Requests a host's access.toml doesn't forward could look successful to a page
- Opening, downloading or seeking large remote files could stall or drop the connection
- Remote chats could send less than the composer showed after a reconnect
- A `tern://omp` link that started Tern could select the wrong chat
- After a reconnect, remote programs lost this computer's microphone and speaker for live voice
- The Files pane didn't follow files opened from a remote Windows host, and their tabs showed the whole path

#### omp & agent chats

- In Antigravity and other ACP chats, `/new` left the old conversation on screen, rewind offered only the first prompt, and repeated image reads lost thumbnails
- The `/` menu cut off its last row
- In the Spine style with a translucent material, menus, panels, pickers and settings showed the chat sharp behind them
- Commenting on a plan scrolled it back to the last Contents pick
- With Bring to the middle on, a waiting agent could take keystrokes meant for a file, page or field
- Chat links were underlined in the accent color instead of their own

#### Tabs

- Claude Code, Antigravity and other programs lost their tab icons after a reconnect
- Tab right-click menus lost Lock session and Unlock session, and omp chats' Copy link to chat
- A dragged tab could stay lifted after switching sessions

#### macOS

- Tern could freeze for seconds after launch, when pasting from slow apps, checking the battery, saving plugin state or toggling Start at login
- Tern crashed on launch before macOS 15.4 when a session had a browser block
- ⌘V sent while a right-click menu was open, as dictation apps do, was lost
- Hiding vertical tabs in Dock layout slid widgets under the traffic lights

#### Plugins

- `tern plugin types` wrote a `tern.d.luau` that luau-lsp rejected
- The Mac window ignored a UI entry's own styles
- A UI entry near the size limit could hide every plugin's blocks

#### iPad

- Settings switches looked stretched when Tern ran in a window
- A long press in a terminal opened the menu instead of selecting text, on Android tablets too
- The chat caret stayed behind after accepting a completion or inserting a line with ⌥Return

#### Carly

- On a phone or in the browser, Carly ignored the model set on her computer, and a changed model reverted after a reconnect

## 0.9.60

### Fixed

#### Windows

- Tern 0.9.59 could show an empty window and never open on Direct3D
- An empty, see-through window showed for several seconds while Tern started after an update

## 0.9.59

### Added

- Plugin and theme CSS can draw content as an 8-bit CRT screen with `filter: retro() crt()`

### Changed

#### iOS & Android

- omp's Background jobs sheet opens halfway up on glass and has a Done button

### Fixed

- Tern could freeze when restoring large sessions, browsing files or Git history on slow drives, or opening files and links in other apps
- Tern could crash when a “Needs you” card switched to another kind of prompt
- The first window could take a few seconds longer to open after an update
- Graphics could stutter, and some blur, shadow and SVG effects were missing, on Linux and Windows

#### omp & agent chats

- Chats could stall when reopening tabs, resizing, loading many images, following file links on slow drives or running busy plugins
- Holding Space to dictate typed stray spaces, and typing spaces quickly could start a recording

#### Carly

- Tern could freeze every five minutes while Carly checked scheduled tasks

#### Remote

- Board blocks failed to open, and ones created from Windows saved their task file to the wrong path

#### macOS

- Opening a tab’s menu could stall

#### Linux

- Tern could freeze when closing a video or showing characters your fonts lack, and crash with Vulkan when opening windows

## 0.9.58

### Changed

- Tab cards use larger icons that match the tab bar and show each tab’s state

#### omp & agent chats

- Your spoken turns in `/live` appear in bubbles on the right, with wrapped text aligned to the left

### Fixed

- Tern could freeze while restarting its background session or reconnecting windows after an update
- Agent chat updates could stall Tern for several seconds, especially with multiple panes or remote hosts open
- Windows with many panes and controls could stall while redrawing
- Tern could crash if a canvas pane changed layout while you were editing text
- Slow startup no longer counts as a freeze before the first window is ready for input
- The title shimmer on working tabs was hard to see in light themes, especially on the active tab

#### macOS

- Tern could appear unresponsive and refuse to open from the Dock or Finder while a background service was running

#### Windows

- Tern could freeze after an update when opening the first window or showing an effect for the first time
- Typing in the font picker could freeze Tern for several seconds

## 0.9.57

### Breaking Changes

- Plugin and theme CSS: surfaces are `--bg-1` to `--bg-6` and washes `--fill-1` to `--fill-4`, replacing the old surface variables; status colors gain `-tint`, `-tint-strong`, `-border` and `-ring`

### Added

- **Import themes**: paste a terminalcolors.com page or a Ghostty or Alacritty scheme into Settings › Appearance › Import theme, or run `tern themes import`
- **Color adjustments**: tune brightness, contrast, saturation, warmth and more in Settings › Appearance or with Adjust colors… in the palette
- **tmux control mode**: run `tmux -CC`, also over ssh, and each tmux window opens as a Tern tab with its panes
- **Full-screen videos**: open a video from a chat or file full-size with its full-screen button or `f`
- **Wikilinks**: type `[[` in Markdown or a note to link another note; ⌘-click the link to open it, or create it if it doesn't exist
- **Word completion**: files without a language server suggest words from the file as you type
- **Tern manual**: Open Tern manual and Search Tern manual…, also in the Help menu, show the built-in docs in a pane, offline
- **Reduce motion**: Settings › Appearance › Reduce motion stills spinners and animations; by default it follows your system
- **Carly's schedule**: the bell lists upcoming actions; select one to see its past runs
- Size splits from the palette with Grow block, Shrink block and Size block to 1/3, 1/2 or 2/3, or keep them even with Settings › Appearance › Panes › Balance splits
- Files pane: sort folders by name, date or your own order, drag files to move them (⌥ copies), Delete to trash, and right-click a folder to Find in Folder
- Shortcuts for Copy relative path, Focus File Tree, Focus Changes and Focus Branches & Tags
- Image diffs have a before/after slider
- Drag a board's lanes by their header to reorder them
- Settings › Keyboard › Clear all shortcuts unbinds all but the essentials, with Undo
- Settings › Appearance › Pane opacity sets how much desktop shows through the panes, apart from the window's Opacity
- Settings › Pinch to zoom text turns off pinch-zooming the text size
- Settings › General › Browser can give new blocks and agents' pages their own profile, and close a block after Open in default browser
- Background profiling (Settings › Advanced, off by default) records where Tern spends its time; `tern perf` shows it
- Send crash reports also reports freezes on desktop

#### iOS & Android

- Custom fonts work on Android
- Android ships an x86_64 build for Chromebooks and emulators

#### omp & agent chats

- **Remote live voice**: omp's `/live` on another machine can talk through the microphone and speaker of the Tern you view it from, with echo cancellation, noise suppression and auto gain (Settings › Agents › Live voice)
- Click inline code to copy it, and rest on a commit hash to see the commit or click it to open its diffs
- Click a pasted-text chip or its inline label in omp's composer to edit its text in the draft editor
- `/btw` notes can Follow up, or Steer with this to send the side conversation to the main chat
- Minimize omp's Console while its program keeps running
- Choose what omp's composer bar shows in omp's Settings › Appearance › Composer Bar
- Dismiss All Finished clears every finished subagent from the tray

#### Plugins

- `cx:notify` posts system notifications while Tern is in the background, and `cx.session:clear_alert` clears a pane's alert
- Window plugins can answer editor hovers with `tern.on("editor_hover", …)`; see the Word Hover example
- `scroll` nodes can report where they rest (`report = true`), `md` nodes take a `cwd`, and a `focus` op naming no field puts the touch keyboard away
- Go SDK: `ui.Picker` takes typed `Anchor`, `Search` and `Modal` fields, and `ui.Image` takes children drawn over the picture

#### Tabs

- Show running tabs… lists every pane where a command or agent is working or waiting on you
- Right-click a session in the vertical tab list to rename, lock or close it, and move tabs between sessions from their menu

#### Remote

- **Attach to running sessions**: connecting to a computer offers its open sessions; `tern remote attach HOST` opens one
- `tern remote pair` pairs your phone with a computer that has no Tern window, such as a server over SSH

#### macOS

- **Browser extensions**: browser blocks run unpacked WebExtensions on macOS 15.4 and later, added in Settings › General › Browser extensions

### Changed

- **Themes by name**: a theme's dark and light versions are one theme (Nord, not `dark-nord`), with a Dark | Light switch in the picker; your picks carry over
- **Even surfaces**: panes, cards and popovers step evenly off every theme's background, so cards stay distinct in light and dark themes alike
- **Shorter menus**: right-click menus hide rows that would do nothing, group variants into submenus and put destructive rows last
- Toggle appearance flips between light and dark, replacing the three appearance commands
- Panes you aren't using redraw at up to 30 fps, keeping the one you're using smooth
- In a git checkout, Files, Changes and Branches & Tags are tabs above the Files pane; Settings › Files › View tabs brings back the dropdown
- Renaming a tab, session or host is a field in a menu instead of a dialog
- Side-by-side diffs switch to inline when lines don't fit
- Search results show syntax colors
- Video controls float on glass over the picture while you point at it
- Scrollbars in terminals and chats float on a rounded glass platter
- Long commit summaries stay on one line, and board card details show their whole title and notes
- Report issue or feature request… can leave out Tern's log
- Settings › General › Updates can turn off automatic omp, ovnfs and ABKit updates, and the release notes after an update
- Scripts without an extension get highlighting and a language server from their `#!` line, and editors use language servers Zed installed
- Tern no longer shows a pop-up when the system blocks a notification
- On Windows and Linux laptops with two GPUs, Tern draws on the integrated one to save power

#### omp & agent chats

- Questions, approvals, secret prompts and permission requests rise out of the composer instead of covering the chat, in omp and other agents alike
- Tool rows are tighter, with tool icons, colored Bash arguments and quieter running and waiting indicators
- Many file previews from one run share an expandable card, and screenshots form a mosaic
- Background jobs are tabs with an × to cancel each one
- A queued compaction is a mark on the context line; click it to cancel
- Ask forms take Other answers in place and let you add a note to any option
- Copy link to session is now Copy link to chat, in the chat's right-click menu
- The agent tray names a newly picked model right away

#### iOS & Android

- Android tablets, unfolded foldables and DeX use desktop text and spacing; unfolded foldables keep the one-pane phone layout
- Long-press text selection works on an upright iPhone, and dragging a handle to the screen's edge scrolls
- In chats, ctrl on the key row offers ^J for a new line, and tapping a `/` suggestion runs it

#### Linux

- Web pages run in WebKit's bubblewrap sandbox wherever it works, with ABKit too

#### Tabs

- Reopen closed tab resumes its omp and agent chats and restarts its editors
- Holding ⌘ (Ctrl+Shift on Windows and Linux) shows tab numbers, as ⌥ does
- Tab hover cards show each pane's full name
- The notification center opens on the first finished or waiting item, on a readable blurred panel

#### Remote

- A saved host that can't reconnect at launch shows its error in Hosts instead of a pop-up

### Fixed

- Tern no longer crashes when selecting text in updating panes or Markdown formulas, editing Markdown changed outside Tern, or going to a symbol in some C and C++ files
- Idle windows no longer redraw nonstop or keep the GPU busy
- Git no longer freezes Tern in repositories with tens of thousands of branches or tags, and shows history and diffs sooner
- Git shows changes in conflicted files and changed submodules, and counts a file name with spaces once
- The Files pane scrolls smoother, no longer selects text while dragging, and no longer opens the wrong file after clicking a compact folder path
- Project search keeps its results as you type instead of flashing
- Notes show formatted Markdown and edit in place again
- Report issue or feature request… sends reports again instead of failing with error 413
- Board cards can be dragged again
- Buttons that show on hover, such as Carly's ×, submenus and toolbars, no longer vanish on the way to them
- Ctrl+A, Ctrl+Z and other editing keys act on a focused text field, and rebinding ⌘1–9 or ⌥1–9 takes the key from Show tab by number
- Shortcuts on Windows and Linux read Ctrl+Shift+J and Ctrl+Enter instead of Mac symbols
- fish panes restore after a restart, tabs name the shell you picked, zsh's `$_` works again, and Space closes the completion list
- Bash completion for docker, kubectl and gh inserts just the word, and Alt shortcuts keep working after programs such as pi
- Command lenses no longer stay over full-screen programs such as `top`, and editors with several cursors show them all
- Scrolling while dragging a selection extends it
- Markdown links no longer take a trailing quote or `)`, and high-DPI images show at full size
- Syntax highlighting no longer stops partway through a file
- Changing a setting keeps a symlinked `settings.json` a link
- Folder pickers find dot-folders such as `~/.agents`
- `tern wait` returns once the command's output is on its block, including two-line prompts with `--until prompt`
- Searching the palette for Go to line, Wrap lines, Next change or Previous change no longer lists the language server commands

#### omp & agent chats

- Chats no longer jump, flash or replay when resuming, streaming, switching agents or returning to a tab
- Long chats no longer lose their newest messages
- Bash previews show output right away
- `/fork` and restored chats start in the shell you picked, including PowerShell, Nushell, sh and dash
- SVGs show as thumbnails, web pages go live on click, and attached images fit narrow panes
- Pasting a screenshot attaches it even when the clipboard also has text, and keys unbound in keybinds (`"ctrl+v": []`) reach omp
- Selections can span chat text and command output, and Shift+click selects in the composer
- Ligatures like `->` render consistently in chat drafts, queued messages, and the transcript
- Copy and paste in an agent question's Other field act on the question instead of the composer
- ACP chats show one thinking-level picker, and `/config` shows whole values
- Clear screen and scrollback no longer starts omp's voice call
- Pages omp opens, such as an MCP sign-in, follow Settings › General › Links
- Thoughts show in full with Fold thinking off
- Agent CLIs such as `hermes` get your keys right away
- Charts give their first six series distinct colors in every theme
- The Spine and Console chat styles line up their composer, context bar, headings and icons
- Queued messages in Console stay aligned with the composer in wide panes
- Pasted text in omp opens as text again in the draft editor (⌃G, Ctrl+G) when Nerd Font icons are active
- Keys typed the moment the draft editor opens land at the caret instead of jumping to the start of the text

#### iOS & Android

- Phones on slow connections such as mobile data connect again instead of timing out
- iPhone loads `localhost` pages again after being locked
- Android tablets can pair by scanning a code again
- Tern on Android no longer keeps a CPU core busy while idle
- Long-press selection works again in Android composers and phone terminals
- Settings › Databases no longer crashes on phones
- Turning an iPhone to landscape no longer garbles pickers, and Files keeps its Back button
- Hardware keyboards: Shift chords and F1–F12 work on Android, and held keys repeat on iPad
- Moving Tern between a phone screen and DeX resizes it
- Menus and sheets on phones close when you tap outside them and no longer overlap their text
- Swiping over Files rows scrolls instead of moving files

#### macOS

- Choosing files on a web page no longer crashes Tern
- Tern no longer keeps asking for access to a mounted network volume, and programs keep iCloud Drive and folder access after updates
- The session daemon no longer shows up as a second Tern in the Dock or blocks `open -a Tern`
- Tabs opened while your Mac is locked show in `tern ls` and on your phone right away
- The Disk widget follows free space as it changes
- zsh-vi-mode no longer prints maximum nested function level reached

#### Windows

- Files whose syntax grammar Tern downloads, such as Dart, PowerShell or Vue, no longer crash Tern
- Pasting images is fast again
- Claude Code chats open when `claude` is npm's `claude.cmd`
- Browser blocks type AltGr characters, open local HTML files as pages, and show their picture under menus with ABKit
- WSL files save, WSL shells started through a wrapper get shell integration, and Linux hosts show `/` paths
- Remote setup and `tern remote serve` work for non-administrators and shells in other languages
- PowerShell and fish panes start and restore without errors
- Language servers such as clangd no longer open a console window
- Git opens repositories when the PC's DNS name is longer than 15 characters
- Open in Tern from Explorer opens on this computer

#### Linux

- Browser blocks keep you logged in after a restart and save downloads to Downloads
- Browser blocks no longer close Tern on X11, play green video on NVIDIA, or miss clicks at non-default font sizes
- Tern no longer stutters every two seconds while a Bluetooth device is connected
- Tern starts on WSLg, and on ARM64 without a usable GPU says so instead of crashing
- `hyprctl`, `swaymsg`, `niri msg` and `ssh -X` work in panes
- On Wayland, pastes follow new copies and notification clicks raise Tern
- Notifications appear while Tern is minimized
- Screen sharing falls back to view-only when remote control fails, as on Hyprland
- The Files pane's git marks update when a file is written in place
- `tern remote install --user` starts at login without systemd
- ble.sh output shows natively, and the quick terminal takes focus on X11

#### Plugins

- `cx.agents:ask` mid-turn no longer leaves the agent stuck working
- `cx:action` and `cx.actions:run` work from handlers and timers
- `reopen` hooks run for chats restored after a session daemon restart
- `tern plugin reload ID` finds a linked plugin's folder once it's back
- `kit.tooltip` with `hover = true` stays hidden until hover, and `scroll` thumbs no longer flash
- Remote pane ids stay exact, and `tern open` in a remote pane reaches `tern.route.open`
- `cx.settings:describe` gives every setting its own full description

#### Remote

- Remote panes keep your prompt style after the host restarts
- Account names with spaces work in Connect from mobile and Add host
- `tern remote serve` no longer keeps a CPU core busy after reconnecting
- Pages in remote browser blocks no longer receive Tern's access cookie
- The Files pane lists a remote Windows host's folders
- Remote hosts use your shell's `SSH_AUTH_SOCK` when Tern opens from the Dock
- Images reload once a host is back, and clicks made while disconnected are dropped
- `tern remote <subcommand> --help` prints usage

#### Tabs

- Right-clicking a tab no longer switches to it
- Closing several selected tabs asks once
- A tab whose only pane you park comes back with its name and color
- Float with auto-hide side tabs hides the top bar too
- Long session names end in an ellipsis
- `tern open --preview` from another session no longer steals focus

#### Browser blocks

- ⌘F, key sequences and ⌥ shortcuts work while a page has focus

### Removed

- Git-flow settings and Initialize git-flow; existing branches and configuration are untouched

## 0.9.56

### Fixed

- Tern no longer crashes while measuring a pane's visible area
- On Windows, icons and chart labels no longer appear as blocks or triangles
- On macOS, opening or restoring a file that uses a downloaded syntax grammar no longer crashes Tern

## 0.9.55

### Breaking Changes

- Plugin CSS: `--pop-bg`, `--pop-glass`, `--modal-bg`, `--modal-rim`, `--glass-tone`, `--glass-veil` and `analytic-lens()` are gone; use `--pop-fill` with `--pop-filter`, or `glass()`
- `plugin.toml`: each UI is a named `[ui.<name>]` table; move `ui`, `slot`, `ui_styles` and `ui_modules` into `[ui.main]` as `entry`, `slot`, `styles` and `modules`
- `plugin.toml`: list `terminal.embed` and `web.embed` in each UI's `capabilities`
- Plugin UIs from a host on an older Tern, or shown in an older Tern, fail with the reason instead of loading without their UI
- Plugin capabilities are no longer granted on install: turn them on per UI in Settings › Plugins

### Added

- **Project search**: press Find twice (⌘F ⌘F, Ctrl+Shift+F twice) or ⇧⌘F (Ctrl+Alt+Shift+F) to search the whole project by file; ⇧⌘H adds Replace
- **Code intelligence**: file editors get completion, go to definition, hover docs, signature help, inlay hints, diagnostics and format on save from language servers
- **AI edits**: ⌘I (Ctrl+I) rewrites the selection from a prompt, and edit predictions (Settings › Files & Editor) suggest your next change as ghost text
- File editors add Vim mode, sticky scroll, a minimap, column rulers, Git blame, visible whitespace, ligatures and relative line numbers (Settings › Files & Editor)
- **Pane gaps**: set the space between pane cards and around the window's edge in Settings › Appearance, or with Change gaps… in the palette
- Files shows photo and video thumbnails in Grid and Gallery, remote hosts included
- Copy from tldraw and paste editable shapes into a canvas block, or an image into an omp chat or a terminal program
- The palette and Settings › Keyboard list the focused plugin pane's shortcuts and can run them
- DevTools can reset live Elements edits and save CSS changes as patch files

#### omp & agent chats

- **Rich blocks in replies**: callouts, folds, tabs, columns, inference pills and side-by-side diffs, in chats and Markdown files
- In Claude Code, Codex and Antigravity chats, click a subagent above the composer to follow it live
- Click a pasted text's label (📄 #3) in a sent message to read all of it

#### Plugins

- Show UI in the sidebar, the widget bar, popovers, dialogs, menus or command lens blocks without a pane, and ship several named UIs
- With your approval, use Git, files and SQLite, read panes, settings and boards, and copy to the clipboard
- `tern.kit` adds selects, switches, sliders, tooltips, tables, split panes, canvas drawing and pointer tracking
- Stylesheets support `@container`, `@scope` and `@starting-style`; blocks can pair a host service with a restricted native UI

### Changed

- **Liquid glass**: menus, popovers, the palette, notifications and floating bars are refracting glass; Settings › Appearance › Glass frost sets how frosted
- **Boards**: one layout for every width, as on the phone; boards keep selection, folds and drafts, and cards take any due date, tags and reorderable subtasks
- **Task manager**: the same table, meters and actions on desktop, phone and browser; swipe a row to quit on the phone; Quit skips processes that changed since you confirmed
- Icons throughout Tern come from one set (Lucide), evenly sized and aligned
- Tab, focused-pane and Settings highlights glide to their new place; phone sheets and held switches and sliders turn to glass
- While Tern's window is in the background, glass frosts over and working glows and shimmers pause
- File editors have softer syntax colors and their own zoom, text size and line height (Settings › Files & Editor)
- The palette's tabs fit one row: Branches and Commits merge into Git, and Sessions lists your hosts
- Shortcuts show as one keycap, with symbols (⇧, ↵) instead of + signs on Windows and Linux, and macOS symbols with Ctrl and ⌘ swapped
- A failed long command or shell shows a banner until you click or dismiss it, instead of a needs-you card
- The Notification Center stacks what's working into one card you click open
- Tiles: pane cards reach the window's edges, right under the tab bar
- Cards, rows and callouts drop their colored edge bars and tinted boxes for a leading symbol
- `rg`, `grep`, `ag`, `ack` and `git grep` results look like omp's: numbered lines grouped by file
- Cargo and Just show build issues inline and open the first error's source
- Git Changes headers are simpler, Unstaged shows line totals, and saved review comments keep their actions in one menu

#### omp & agent chats

- **`?` answers in a glass card**: thoughts stream in as omp works, and a proposed command shows what it does before you run it
- Messages sent while Claude Code, Codex or another ACP agent works interrupt it, as in omp; Ctrl+Enter (Ctrl+Q) sends after the turn instead
- Tool calls in Reader and Spine hang off the conversation line, which glows while they run and ends in success or the exit code
- Folded chat titles shimmer while working and turn green when done
- Run reviews list every file the agent wrote with A, M, D or R badges, and fit small windows
- Agent questions keep Other with its choices and Submit in reach

### Fixed

- Resizing a window with many panes no longer stutters
- Typing in Settings search no longer freezes the window for a moment
- The DevTools element picker can pick the tab strip without moving the window, and keeps DevTools focused on macOS
- New files in Git Changes show their line count before you stage them
- In diffs and reviews, expanding unchanged lines works on the first click, and toggling whitespace (¶) no longer flashes
- The caret and text in chat composers and form fields stay aligned at any terminal line height
- Clicking a notification banner dismisses it at once

#### omp & agent chats

- Long conversations no longer crash with “virtual row budget exceeded” or lose messages after folded work while you scroll
- Opening a subagent's chat no longer blanks the pane for a moment
- Pasted text opens as text again in the draft editor (⌃G, Ctrl+G)
- SVG figures in replies no longer stop drawing partway or show their source
- Pictures from tools appear with file previews under Working and Worked for
- Empty agent chats no longer show an extra scrollbar or jump as you type
- Typing `?` puts the caret after its badge, and the folder chip no longer flickers in a narrow composer
- omp sessions with 7- or 8-letter card codes show their icon on Deck tiles instead of the whole title

### Removed

- Tern 0.9.8 and earlier can no longer reach a host by its endpoint id, only by its address
- The menu beside a bash command's Raw/Pseudo switch in omp chats

## 0.9.54

### Added

- **Browser tabs**: browser blocks get a tab strip like Chrome's; + or ⌘T (Ctrl+T) opens a tab, and links that open a new window open one
- **Plugin grammars**: plugins can highlight more languages with `.sublime-syntax` files, no code needed
- Open syntaxes folder in the palette, and Add a language… in a Markdown code block's language menu
- Bun version prompt segment (Settings › Terminal › Prompt)

#### omp & agent chats

- Audio you attach shows its waveform, and recordings you send play as voice notes
- Persistent thinking shows as ∞; on phones, the effort menu lists the current model's levels

### Changed

- **Ripples**: Settings › Appearance › Ripples (Off, Subtle, Full) replaces Bell ripple, and dropped files ripple the terminal; Bell ripple on becomes Full
- Grammars in your syntaxes folder apply as you save them, without a restart
- Short confirmations are smaller and no longer replace Undo buttons, warnings or errors
- Browser blocks have a roomier toolbar, and website data shows as an avatar

#### omp & agent chats

- Long composer messages wrap under the leading tag (such as Spotlight) instead of beside it

#### iOS & Android

- Browser blocks on phones work like Safari: controls at the bottom, tabs as tiles, swipe the address to switch
- Code runs on phones finish in place; Peek appears only when the result is out of sight

### Fixed

- Audio and video in plugin and omp views play instead of showing No preview

#### omp & agent chats

- The thought before an answer no longer sits a blank line below "Working"
- The composer's leading tag no longer loses its top border, and matches the model pill's font

#### Windows

- Blocks and command lenses work in xonsh when a `C:\dev` folder exists

## 0.9.53

### Added

- **Math and TikZ in Markdown**: ```` ```math ````, ```` ```latex ```` and ```` ```tikz ```` fences show as typeset math and drawn pictures, in files and chats

#### Plugins

- Style sheets support `resize` (a corner grip to drag text areas bigger) and `repeat(auto-fill | auto-fit, …)` grid tracks

#### omp & agent chats

- `tern plain COMMAND` runs a command with its own interface instead of Tern's, in any shell: `tern plain claude` skips Tern's chat, `tern plain omp` shows omp's text interface

### Changed

#### omp & agent chats

- `claude`, `codex`, `copilot` and `agy` open in Tern's chat even through an alias, a wrapper function, `env`, `command` or a full path
- omp's rewind page lists every thought and tool call on its own row, so ↑/↓ step through each one

### Fixed

- Needs-you cards stay at the top right while you look at the waiting pane, and their Options menu opens in front of the Notification Center
- Files and folders in `ls`, `tree`, `find`, `git ls-files` and other listings show one icon, the one Files shows, instead of two

#### omp & agent chats

- Claude Code, Codex and other ACP chats fold their work under "Worked for …" like omp's, and list the files a read opened instead of their contents
- Hovering a link in one chat no longer opens a second preview in the chat split beside it
- File paths in tool results show one icon before the path instead of a second one mid-path

## 0.9.52

### Added

- **Needs-you cards**: approvals, questions, sign-ins and failed commands wait at the top right until you handle them; answer, peek or snooze from the card
- **Notification Center**: the bell lists what needs you, what's running and past notifications; ⇧⌘I (Ctrl+Shift+I) reaches both from the keyboard
- **Peek next waiting** (⇧⌘U, Ctrl+Alt+U): brings up the pane that has waited on you longest; press again for the next
- **Screen tabs**: Mac and PC shortcuts translate both ways (⌘C ↔ Ctrl+C), and **Sound** plays the other computer's audio
- Type `/` in Go to directory, Insert path and folder pickers to browse from the root
- `tern acp --effort <level>` sets the agent's reasoning effort

#### omp & agent chats

- **Edit a prompt**: the pencil under your message, or Esc Esc, rewinds the chat to it so you can change and resend it
- **Live tangents**: omp's `/tan` tangents run as cards in the chat; click one to message it
- Hover a run's change count to see the files it touched; click it to review just those edits
- File links show the file's icon and preview it on hover
- Click the folder in omp's composer bar to move the session to another directory

#### Files & viewer

- **Structured data files**: JSON, YAML, TOML, `.env` and more get an editable outline beside the source (⌘E / Ctrl+E) that keeps comments and formatting
- **Project files**: `package.json`, `Cargo.toml`, justfiles and GitHub workflows open as forms to run scripts, recipes and workflows and update dependencies
- **Lockfiles**: see what changed since the last commit, why each package is there and what's locked at several versions
- **JSON Schema**: data files are checked against their schema, with value pickers and typo fixes
- **Archives**: browse ZIP, tar, 7z, RAR, ISO and app packages, and open any entry
- **More viewers**: fonts, PowerPoint slides, spreadsheets, EPUB, ODT, RTF, email, Mermaid and Graphviz diagrams, and more 3D models
- JSON Lines open one record per row, with filters and jq-style queries
- `.gitignore` and similar files show what each rule matches and why a path is ignored
- Dozens more image formats, including AVIF, HEIC, JPEG XL, PSD, OpenEXR and camera RAW
- Details for media files, ML weights, executables, certificates, keys, calendar invites and contacts
- Flame graphs open pprof, Chrome trace, speedscope, Firefox profiler and `perf script` captures
- TLA+ syntax highlighting
- Settings › Files & Editor can open data files as plain text and turn off online version and schema lookups

### Changed

- Draft editors save when dismissed; choose **Discard** to keep the original
- Selected rows use a quiet gray highlight
- PiP cards tilt toward the pointer on hover
- Split panes in the Tiles layout and Islands density meet with square corners
- In text fields, Ctrl+Shift+←/→ select by word on Windows and Linux (and Macs with Ctrl and ⌘ swapped) instead of switching tabs

#### omp & agent chats

- **Branches on the rewind page** (Esc Esc): turns that branch carry a mark; browse their branches as cards with ← →
- Typing `claude`, `codex`, `copilot` or `agy` opens Tern's chat with your flags applied (resume, model, prompt, permissions, …)
- The model picker rises from the composer; ← → set the thinking level, shown as a ring on the model chip
- Permission requests show one button per answer
- Antigravity's tool calls read like Claude's and Codex's: commands, diffs, searches and a to-do list
- omp's eval cells show each call as one readable line
- Thoughts fold once the agent moves on, and pictures in a row sit side by side
- ⌥↑/⌥↓ in omp's composer move by paragraph (⇧ selects)
- Click the session mode to switch it
- Tabs in command output follow Tab width and copy as tabs

### Fixed

- Database tables, SQL results and icon-heavy views scroll more smoothly
- Large `ls` listings return to the prompt faster and scroll as a table
- A busy DevTools window no longer slows the window it inspects
- Images copied from the viewer keep their size, and SVGs stay vector
- PDF pages with JPEG 2000 images show their pictures
- zsh Tab completion no longer lists matches twice
- Mentioning `$$` in messages and Markdown no longer turns nearby text into a formula

#### omp & agent chats

- Typing into omp's terminal interface (`PI_TUI_NATIVE=0`) works again
- Math in thoughts renders again
- `@file` mentions open when clicked
- Pasted screenshots keep full quality
- Subagent chats open at their latest message and look like the main chat
- The rewind page highlights exactly what you're on, even folded tool calls, and ↑/↓ pass a folded `+N` group in one press
- Typing in a draft no longer pushes the last word onto a new line
- Long inline code wraps with the surrounding text
- Menus in omp's settings no longer open under the settings below them
- Question sheets, the error banner and Retry buttons no longer overlap or misalign

#### macOS

- With Ctrl and ⌘ swapped, Ctrl+arrows move by word and Home/End go to the line's start and end

### Removed

#### omp & agent chats

- Fork from here under replies: edit a prompt instead, or use `/fork`

## 0.9.51

### Changed

- Tern installs its own updates and omp, ovnfs and ABKit builds only when Stencil signed them

#### iOS & Android

- omp's background jobs line up over the folded composer instead of hanging in midair from a working row that isn't there

## 0.9.50

### Added

- Right-click a folder in a git file tree to stage, discard, stash or ignore it, save it as a patch, or open a terminal there
- Select several files in git file lists with ⇧-click, ⌘-click (Ctrl-click) or ⇧↑/⇧↓ to stage, discard or review them together
- Browser blocks in remote panes can open your own computer's `localhost` (Settings › Hosts › Browser blocks › Remote panes reach localhost)
- Tern in the browser highlights syntax in code, Markdown and diffs

#### omp & agent chats

- **Antigravity in Tern's chat**: `agy` opens Google's Antigravity CLI as a chat, like `claude`, `codex` and `copilot`

#### Tabs

- Drag the side tab bar's edge to resize or hide it, double-click it to reset (Settings › Appearance › Resizable side tabs)

### Changed

- **Post-quantum host keys**: remote hosts now use Ed448 paired with ML-DSA-44 keys (Yes, Ed448!)
- **Flatter controls**: buttons, fields, chips and keycaps drop their capsules and glossy rims, selected rows stay neutral, and small toggles show icons
- Light themes use stronger accent colors
- Settings buttons and menus match the size of its segmented controls
- The find bar's toggles and replace buttons sit inside their fields
- The commit box is one row with icons for Write it and Amend; Commit writes a message first when there is none
- Stashes in the Refs tab list as rows with their age
- Review changes drops the key list under its files
- With Files open in the Tiles layout, tabs start above the terminals instead of the file tree
- Resize edges of Files and side tabs no longer show tooltips
- Long arrays in JSON views are compact: short values pack ten to a row, booleans show as ■ □ strips, and long arrays fold into index ranges
- Holding ⌥ (Alt) scrolls five times faster everywhere, not only in terminals
- Emoji look the same on every platform (Twemoji), in terminals, Markdown, code and SVG
- Scrolling under glass bars uses less GPU

#### omp & agent chats

- omp's background jobs branch off the working row with their purpose, latest output and clock (click one to open it); the agents tray holds agents only
- Pasted text opens as text in the draft editor (⌃G, Ctrl+G) instead of a token, as in omp's own editor
- Plan review groups its Approve variants under one Approve and execute ⌄ button, with icons for Copy and Edit in $EDITOR

#### iOS & Android

- Sheets and menus, such as pane actions and New tab, float with rounded corners, fit short content, and run edge to edge when pulled to the top
- On iPhone Duo, backgrounds extend under the side bar while content stays clear of it

#### Windows

- PowerShell runs your `$PROFILE` scripts again, so tools like zoxide, oh-my-posh and conda work in new panes

### Fixed

- Scrolling and animations on fast displays (such as 165 Hz) no longer stutter while the system is busy (macOS)
- A window moved to another display no longer strobes until resized (macOS)
- Scrolling a file with a mouse wheel, or jumping to a line in it, no longer stutters
- SVG images with wide blurs or shadows no longer freeze the screen for seconds
- Large SVGs stay responsive while zooming and panning
- Closing a notebook or agent chat frees the memory its images held
- Tab and pane shortcuts no longer act behind a block shown over the tab (such as Review changes) or a pane brought to the middle
- Stage with AI no longer leaves some of its picks unstaged while another program runs git, brings along the imports they need, and reports failures
- Files listed by a command in a folder under your home (`ls ~/notes`) open on ⌘-click (Ctrl-click)
- Tooltips stay readable over translucent windows
- Tooltips with two shortcuts show them on two lines instead of breaking words, and Ctrl+Shift shortcuts show as keys
- Emoji on glass bars and tooltips no longer show as black shapes
- Multi-line text fields show one focus outline instead of two
- AI usage widgets in the Rings and Accounts styles keep the percentage beside the gauge, and their rings no longer blur together

#### omp & agent chats

- Pictures on swipe deck cards show whole instead of cropped
- omp's composer bar no longer shows the branch twice after the chat was open on your phone

#### iOS & Android

- On an unfolded iPhone Duo, the keyboard no longer covers the composer
- The status bar no longer stays white over a light theme after a slow launch

#### Windows

- After a `?` answer in PowerShell, the next prompt no longer hides under the answer card
- PowerShell profiles using `Set-StrictMode` no longer show a red error at every prompt or keep Tern from tracking the pane

## 0.9.45

### Added

- Close the image viewer by sliding the image up or down, with a drag or a two-finger swipe
- Plugin stylesheets can use mask images, `object-position`, and logical sizes and spacing
- `tern remote doctor` takes `--punch` before or after the host

#### omp & agent chats

- The Work Tape splits a shell step into the programs it ran, each with its timing and whether it failed; click one to move the time cursor there (needs the latest omp)

### Changed

- **Faster drawing**: Tern draws each frame up to 60% faster, so scrolling, typing and busy agent chats stay smoother and use less power
- Generating a commit message spins only the button you pressed, Commit or Write it, at full brightness instead of dimmed
- Tab numbers appear only after ⌥ (Alt on PCs) is held alone for half a second, so chords no longer flash them
- Wide Markdown tables scroll sideways with the first column pinned, and columns of paragraphs fold under each row (click its first cell to toggle)
- Rounder pane cards in Tiles and with Islands
- With Islands, the quick terminal is a single card with Keep as a tab and Clear inside it
- `tern ctl quit` run in a pane no longer quits that Tern window; pass `--control` to pick the one to quit

#### Files pane

- **Redesigned Files pane**: it sits on the window's glass, your panes make room as it slides in, and Files, Changes and Branches & tags drop down from the folder name at its top
- Scrolled into a folder, one path line names the folders you're in; click one to fold it
- Clicking a file in Changes opens its diff instead of the whole file
- New file (⌘N) and Collapse all (⌘←) moved to the ⋯ menu, and the branch to the Branch widget

#### omp & agent chats

- **Compact omp in the quick terminal**: Summon grows from the composer to your latest exchange; the earlier-turns pill opens the history
- Fold work is on by default: tool calls and thoughts group under "Worked for …"; turn it off in Settings › Agents › Chat
- In Summon and small panes, the model menu, completions and context breakdown show a few rows and scroll

#### iOS & Android

- **Richer Live Activities**: the Lock Screen and Dynamic Island show each agent's progress, subagents and tokens, answer questions with a tap, and sum up finished turns
- The iPhone drawer fits more of each tab's title, with a running tab's elapsed time in place of its chip

#### Windows

- New panes run PowerShell 7 when it's installed, and PowerShell skips your `$PROFILE` scripts

### Fixed

- Resizing the window no longer leaves the Files pane floating over your panes or pushing them aside
- Dragging a tab onto a shorter one beside it moves it there instead of snapping back
- Panes dropped or moved into a tab fill it in even rows instead of each halving the last
- SVG images and Mermaid diagrams draw closer to a browser: symbols such as ✓ no longer show as boxes, plugin styles and filters apply, and theme colors no longer turn black
- Long limit names no longer spill out of AI usage cards
- A browser's picture in picture no longer shows up half drawn
- Parked pane previews on large windows show the chat full size and centered

#### omp & agent chats

- Questions starting with an emoji no longer crash Tern's background service
- Chats and commands resumed after a restart are tracked again: stopping one updates the prompt, and one still running comes back after the next restart
- Long chats hitch less when switching conversations or scrolling
- The tray's "N done" card counts every agent in it (needs the latest omp)
- The `@` list and other composer pickers shrink as you type instead of leaving empty space
- ← and → step through every picture under "Working", not only those from the same read

#### iOS & Android

- iPhone notification banners show fully below the status bar, follow your finger after a long press, flick away, and no longer time out while held
- Holding the space bar and sliding moves the cursor in text fields on iPhone and iPad
- In an iPhone chat, the `@`, `^` and `#` suggestions sit above the composer, insert on tap and look as on the Mac
- The + in an iPhone chat's composer is bigger and opens on the first tap, and holding the composer raises its agents in one motion
- An iPhone chat's composer no longer leaves a gap after rotating, or jumps a long draft when the keyboard resizes
- The ⋯ sheet on iPhone names a tab once, and its header no longer overlaps Done
- Git on iPhone: commit subjects stay on screen, buttons no longer pile up, the commit bar no longer covers the changes, and diffs no longer open without them

#### macOS

- Force-quitting Tern no longer closes shells and agent chats restored after an earlier restart
- Programs running through an update or restart keep Tern's permissions, such as Full Disk Access and Local Network

#### Windows

- Windows PowerShell panes no longer open with a red `Get-PSReadLineKeyHandler` error

## 0.9.44

### Fixed

- The selected tab's highlight no longer stops halfway when you change panes right after switching tabs
- Tern no longer crashes while you edit text fields or Markdown files (the / menu, inserting images, drag-selecting), click past the end of a long wrapped line, scroll, or view something very detailed such as a huge SVG
- Tern, its background service and `tern-remote` no longer crash when the system runs low on memory or threads
- `tern-remote` no longer crashes on a flaky connection whose address keeps changing

#### omp & agent chats

- omp's composer no longer hides below the quick terminal's card in its Summon style
- Tern no longer crashes when a diff in a chat rewraps or an agent rewrites a reply while typing it out
- Chats no longer crash or show stale table rows after reconnecting to a remote machine or the background service

#### iOS & Android

- Slower iPhones and iPads no longer close Tern during its first launch
- Tern on iPhone and iPad no longer crashes now and then in long sessions, or when you pick a keyboard suggestion after sending a message

#### Linux

- Tern no longer crashes at launch with an incomplete Vulkan or EGL driver, and opens on Wayland when `$DISPLAY` is set but no X server answers
- On KDE Plasma, Tern no longer freezes when you open a browser or return to a tab with one
- With fractional scaling on KDE Plasma, the window no longer shakes by a pixel while something animates
- In light mode, an unfocused chat's composer and other glass bars no longer show white text on a light background

#### macOS

- Tern no longer crashes at launch on macOS 12 and earlier, or when macOS has no open or save panel to give it
- Phone notifications and commit avatars keep working after Tern.app is moved or deleted while its background service runs

#### Windows

- Tern and `tern-remote` no longer fail with "failed to wake I/O driver" when Windows runs short of resources
- Tern no longer crashes when the devtools' Device toolbar resizes the window

## 0.9.43

### Added

#### omp & agent chats

- omp uses your Tern Stencil sign-in when it has none of its own

### Changed

- Smoother scrolling and tab switching with many panes and agent chats open

### Fixed

#### omp & agent chats

- Thinking, tool calls and edits no longer go missing after Tern stalls briefly
- omp chats recover from a hiccup in every language, not only English

## 0.9.42

### Added

- **Font picker**: font fields in Settings and the database format bar suggest your installed fonts as you type, each shown in its own face
- File, note and browser blocks close with a × at the end of their toolbar
- ⌘R (Ctrl+R or F5 on PCs) reloads a browser block

#### Plugins

- Pickers can hold long lists: send a slice with `window`, and Tern asks for more rows with a `range` event as they scroll into view

#### omp & agent chats

- Working and Worked for headings show the whole run's Spotlight savings, with a shooting star above 10k tokens

#### iOS & Android

- **Share pictures to Tern**: share photos and screenshots to Tern to attach them to an agent chat's prompt

### Changed

- Large tables, CSV and Parquet files open without freezing the window, showing their first rows while the rest loads
- With a single session, the tab bar shows only tabs; ⌃⌘K (Ctrl+Shift+Space) still switches and creates sessions
- Shell tabs in your home folder are named after the shell (`zsh`) instead of `~`

#### Windows

- The installer and Tern now show Stencil Labs, Inc. as their verified publisher

#### omp & agent chats

- Edits and reads across several files list the file names instead of a count

#### iOS & Android

- **Leaner drawer**: host, connection, search and the cards toggle share one top line, tabs that need you lead the list in place of the Needs you row, and split tabs no longer list their shown pane twice (Appearance moved to Settings)
- Tidier card view: pane counts sit beside titles, a + beside each session replaces the New tab card, and the current tab is outlined all the way around

### Fixed

- Typing in Settings search no longer briefly freezes the window
- With ABKit, pages scroll with the keyboard again after a trackpad scroll and settle on snap points (needs the matching ABKit build)
- A web page partly under the park pile no longer shows zoomed and shifted after its pane resizes
- Tab peek, zoomed tmux rows, picture-in-picture guides and pane header status icons no longer show stray colors, backgrounds or borders, and workplane tiles no longer shrink while pressed

#### omp & agent chats

- Scrolling long chats with Fold work on no longer stutters
- Fold work also folds lone tool calls, the last step of a cancelled or interrupted run and long thoughts, and keeps consecutive thoughts together with the work they belong to
- Background jobs that finish together report how many finished, failed or stopped instead of all showing the worst status, and a running command's card shows its progress instead of an empty line
- The @ picker stays inside the pane when the interface is zoomed in
- Provider avatars no longer react like buttons, and the Spine style no longer outlines the prompt

#### iOS & Android

- Tern no longer closes right after opening on iOS 18 and 26

## 0.9.41

### Added

- **Agents come to you**: with Settings › Agents › Notifications › Bring to the middle on, an agent waiting on you in another tab or session comes to the middle of the window to be answered, then goes back; Esc leaves it in the inbox
- Type and move things on a pasted image or canvas: double-tap or double-click with the pen to write, and drag text, notes, shapes and arrows to move them

#### omp & agent chats

- **Fold work** (Settings › Agents › Chat, or the palette): an agent's tool calls and thoughts group under "Working", then "Worked for 39.6s", one line per step; click a step or the caret to open it
- **Fold thinking**: a thought reads as a "Thought for 5s" line that opens into its steps
- Thought lines (Settings › Agents › Chat): how many lines a folded thinking step keeps

### Changed

- Switching between light and dark is quicker in large windows
- Notification banners slide off to the right when they time out
- Transparent images in the lightbox and file blocks sit on black or white instead of a checkerboard
- Mermaid diagrams use the interface font and your theme's colors
- Reviewed files in a review get a check beside them instead of a Mark reviewed button

#### omp & agent chats

- **Work Tape**: zoom and pan the timeline (pinch, scroll or W/S; F fits a step, 0 shows it all), with steps colored by the kind of work and the selected lane's breakdown below (needs the latest omp)
- Fold work and Fold thinking replace Fold tool calls and Expand thoughts and start off, so chats show every call and thought in full; Fold thinking into tool calls is gone
- Chat style, Context line and Keep composer open moved to Settings › Agents › Chat
- Thoughts read as steps on a line: the chat no longer jumps while one streams, older steps fold smoothly once it ends, and a line the model repeats shows once with a count
- What you type into omp shows at once, even before its composer appears or while it's busy
- Attachments show their chip at once, with a progress bar while they load
- Clicking an agent's name in a reply, or its tile in a wait card, opens its chat; a command's tile shows its live output (needs the latest omp)
- Images an agent reads gather into a row of cards: rest on one to preview it, click to open it (needs the latest omp)
- Diagrams, SVG figures and pictures in replies sit centered at their own size
- Finished background agents and commands read as one quiet line and fold into work runs (needs the latest omp)
- Agent-to-agent IRC messages read as one compact quote that folds to a single line after a few seconds
- Usage and the Copy and Rewind buttons appear when the pointer rests on a message, not as it sweeps past
- In the Console style, attachments look as omp draws them in a terminal

#### Carly

- Carly's steps group like an agent's work: her last few under "Working", folded under "Worked for 31.0s" when she's done

### Fixed

- Pasting a large image or screenshot no longer stalls the window or holds back the keys you type meanwhile
- Tabs slide into place instead of jumping when you open or close one in a full tab bar

#### omp & agent chats

- The Work Tape stays smooth while a large fleet of agents works
- Tables in replies fit the reply instead of scrolling sideways when a cell holds a long name
- Nerd Font icons in SVG figures and Mermaid diagrams draw as icons instead of boxes
- Esc Esc opens the rewind page at once instead of flashing blank
- omp no longer shows a toast on top of a banner saying the same
- "Worked for …" rows open on a click anywhere, no longer split in two at a status notice, and show the right time when the work ends without an answer

## 0.9.40

### Added

- **Interface languages**: Tern speaks 43 languages, following your system or the one you pick in Settings › General › Language, and switches without a restart
- **Built-in manual**: `tern docs` reads and searches Tern's documentation, offline
- **Screen tabs**: zoom and pan, go full screen, hand the pointer and keyboard to the other computer, and change the stream's quality without reconnecting
- **Files & Editor settings**: one page for the Files pane, Markdown, line numbers, wrapping, auto-save and your external editor
- Find pane in all sessions… (⌃⌥⌘K, Ctrl+Alt+Shift+Space) and the palette's Panes tab jump to any pane of any session
- Send to Agent… in a file's menus and the Files pane puts the file's path in an agent's prompt
- Hold a dragged block over another tab to open that tab and drop the block there
- Browser blocks of another computer's panes reach that computer's local servers, and agents there can drive browser blocks in your window
- A code file's toolbar shows its encoding and line endings
- Settings search understands everyday words such as "dark mode" and "word wrap"
- Plugins can ship translations, give their blocks a tab of their own and draw scatter charts

#### omp & agent chats

- **Glance**: omp's tray keeps running and finished agents and jobs in view, failures first, with Retry or the result on each card (needs the latest omp)
- **Threads**: click an agent's name in a reply to unfold its live steps right in the conversation
- **Work Tape**: every agent and job on one timeline you can scrub (the tray's Tape button, or `/hub`)
- **Swipe decks**: answer a run of yes/no questions by swiping cards right, left or up
- A background agent that finishes leaves a receipt with what it changed, its time and its cost
- ⌘. (Ctrl+Alt+.) moves the keyboard into the tray
- Start a message with `@agent` to send it to that agent
- The model switcher charts your models' price against their intelligence (needs the latest omp)
- Clicking a file path in a tool call opens the file beside the chat
- Markdown colors (Settings › Appearance) can follow your theme in every chat style

#### iOS & Android

- Swipe up on the key row's arrows for Home, End, Page Up and Page Down
- OpenGL ES switch (Settings › Advanced › Rendering) on Android, for phones whose graphics driver draws Tern wrong

### Changed

- Close empty sessions (Settings › Sessions › Closing) is on by default: a session closes with its last tab
- Alerts, menus, popovers, Settings pages and the palette have a cleaner, more Mac-like layout
- Tabs, the session switcher and the inbox show what waits on you, failed or finished by shape as well as color, as omp's tray does
- Lenses are now called Command views, and Settings › Keyboard lists only the shortcuts that apply
- Reviewed files in the changes list carry a Reviewed mark instead of a checkbox
- Flowcharts too wide for a narrow pane are drawn top-down instead of shrinking to an unreadable strip
- The CPU card, the task manager and database plots are easier to read

#### iOS & Android

- The phone and mobile browsers show every session and tab of a computer at once, from all of its windows (once the computer runs this version too)
- Alerts, sheets and picked answers on the phone look more at home on iOS

#### omp & agent chats

- **Calmer `?` answers**: while omp works, one line shows what it's doing, then makes way for the answer
- A `?` line reads as a question rather than a broken command, and `?` can answer questions about Tern itself
- omp in Tern's agent blocks and chats knows it runs in Tern and how to drive it
- omp's `@` mention list opens upward from its search bar and completes what you type (needs the latest omp)
- Copy message on a sent prompt copies its pictures too (needs the latest omp)
- The first run of Claude Code, Codex or Copilot asks how to open it in an alert instead of the terminal
- The tray blurs what scrolls under it and folds finished agents into one ✓ with a count, and pickers get compact buttons

### Fixed

- Resizing the window no longer shows a program's output half-drawn
- The highlighted row in the palette, menus and lists stands out again in every theme
- Agents and programs Tern starts run the right `tern` again, and on macOS a `tern` link to an older Tern moves to the one you launch
- Clicking a tab no longer picks it up to move it when the mouse moves a little
- Connections over Tailscale no longer fail when the other computer runs an older Tern
- In zsh, Enter runs commands again when a syntax-highlighting plugin loads late
- `?` questions no longer break in fish or run in the wrong folder in PowerShell
- Git blocks open in repositories that use Git LFS when Tern starts from the Dock
- Markdown files show their images from local paths, `file://` and `data:` URLs
- Copying from a Markdown note gives plain text; Copy as Markdown keeps the formatting
- Browser blocks no longer blur beside other panes, and show another computer's HTML files instead of a blank page
- In Screen tabs on Windows and Linux, Ctrl reaches the other computer as Ctrl
- After an update, `tern remote serve` runs the new version
- `tern web serve` reports an error instead of freezing the browser tab
- Closing an empty note no longer leaves an empty file behind
- A git block on a folder that isn't a repository can be moved and closed again
- Controls in Settings sit centered in their rows, and long host names no longer run under the Files pane's buttons
- The button that jumps to a pane's latest output no longer sits on a dark square
- Clawdi stops purring once you stop petting it

#### omp & agent chats

- Request stats and the context line show again without hovering, and no longer overlap the answer's footer
- The `@` mention list no longer covers your message in short panes or stays up after you switch away
- Copying from the composer and replies keeps collapsed pastes whole and inline code on its line
- Scrolling a long draft no longer stops at the cursor, and suggested word endings stay put while you select
- Inline code in reply tables no longer spills into the next column, and list headers no longer cover rows
- Toasts from panes you can't see no longer pop up over the one you're working in
- Claude Code's shortcuts (Ctrl+V for images, Ctrl+R for history, Esc twice and the rest) work in Tern's agent chats
- Double-clicking in plan review no longer copies the word under the pointer
- Agent names and the tray scrubber's label fit their space instead of being cut short or running off the edge

#### iOS & Android

- On Android, Tern no longer stutters when the GPU or the display falls behind, as on Pixels that lower their refresh rate
- Tapping Latest in a chat no longer opens the keyboard
- All agents opens omp's agent hub again, and Kill agent works
- Open in Default App works on Android
- Typing punctuation with SwiftKey on Android no longer erases the line

#### Windows

- fish in WSL works with the Files pane and file links, and file links open in the pane's own WSL distribution

#### macOS

- Programs in Tern's panes keep Local Network access after Tern updates

## 0.9.39

### Changed

- On Linux, web pages no longer need bubblewrap: Tern starts them without WebKit's sandbox, so where bubblewrap can't run they open in WPE WebKit instead of WebKitGTK
- The interface is set in Geist again on macOS instead of the system font; type `system-ui` in Settings › Appearance › UI font to keep the system font

### Fixed

- On Linux with ABKit installed, opening a web page (or an agent's browser) no longer freezes Tern and then closes it
- On Linux with an NVIDIA GPU under KDE Plasma, Tern's windows no longer freeze while the compositor holds their frames

## 0.9.38

### Added

- **Ask omp from the terminal**: start a line with `?` to ask omp
- Place new blocks setting (Settings › General › Tabs and splits): open new blocks to the right, below, or wherever they fit
- Plugins can hide any context menu item, Copy included, with `hidden = true` in `actions.menu`

### Changed

- **Refined look**: a cleaner interface set in the system's sans-serif font
- **Smoother motion**: panes, tabs, peek and Mission Control move naturally and pick up where they are when interrupted
- Copying from an omp chat or Markdown view copies plain text; right-click › Copy as Markdown keeps the formatting
- Italic text in the default UI font now uses Geist’s own italic face instead of slanted regular text

#### omp & agent chats

- **@ mention search**: `@` in omp's composer opens a search bar for files, models, agents and more

#### iOS & Android

- Touch and hold responds with a press and a haptic tap before its menu opens
- The phone key row shows all four arrow keys at a prompt
- Bars, sheets and the chat composer are frosted glass on Android, as on other platforms

### Fixed

- Tern no longer crashes when pointing at text next to some kinds of spaces, or when a screen reader catches up on a busy tab
- `tern` commands no longer crash when their output is piped into a program that exits early
- Notes on a session or block are no longer lost when it closes
- Settings changed in one window are no longer lost when another window saves
- Park pane (⌃⇧↓) works on rendered Markdown blocks
- Notebook code cells show their code again
- Transparent images show on the theme's background instead of a dark board
- Clawdi shows that it's thinking while omp works
- bash: Tab after a history search (Ctrl+R) keeps the command it found
- Focus tab list keeps focus when a program in a pane finishes
- Browser blocks stay sharp when another pane has focus and scroll again when zoomed
- PDF previews in `tern web serve` no longer freeze the browser tab
- Scrollbars at the window's right edge can be dragged again

#### omp & agent chats

- Long chats scroll more smoothly, and resizing blocks beside them no longer freezes the window
- omp keeps up to speed after its window was covered, minimized or moved to another Space
- The composer bar fits narrow and unfocused panes, and its stop button stays clear on see-through windows
- The "Copied" chip shows above omp's overlays
- Plan review renders Mermaid diagrams, keeps comments beside the text, and double-clicking edits the plan
- Ask's questions keep their place as you answer and move between them, and no longer dim while you have a draft
- Tall `/btw` notes keep their header in view while scrolling
- The `/` command list shows full descriptions
- Reopening Tern or reconnecting a phone no longer replays old notices

#### Plugins

- Clicking a modal overlay's backdrop reaches `actions.outside`, so the plugin can close it
- Esc closes a plugin canvas opened as a glimpse, and the glimpse takes the keyboard when it opens

#### Remote

- File links and the Files pane work in WSL panes on remote Windows hosts

#### macOS

- Right-clicking with a trackpad press keeps the context menu open
- Animations no longer stall while the window sits idle
- Programs that keep running through an update keep their Local Network and other permissions

#### Windows

- Tern no longer crashes at launch on Windows 7

#### Linux

- The Tern daemon no longer crashes when a terminal fails to start in Termux
- The quick terminal opens in front on niri and other Smithay-based compositors
- Window edges no longer swallow clicks on X11 tiling window managers

#### iOS & Android

- Holding a message in an agent chat previews the whole message
- Tern on Android 12 and older no longer crashes at launch
- Links and Share work on Android

## 0.9.37

### Added

- **Program resume**: editors, coding agents and other tools that support it (omp included) come back where they were after a crash, reboot or restart
- `tern ctl clawdi` controls your desktop pet from the command line: show, hide, move or resize it, or play its reactions
- Plugins can show a meter that moves with a live audio level and a picker that lays its items out as tiles

#### omp & agent chats

- **@ mentions**: type `@` in omp's composer to pick files, models, agents, sessions, pull requests, issues and more right at the prompt (needs the latest omp)

#### Carly

- **Hold Space to dictate**: what you say goes to Carly when you let go (needs omp's speech-to-text)
- Carly reads, searches and edits files and runs commands on her own

### Changed

- Buttons show their shortcut as a quiet hint after the label, and destructive buttons are less loud
- The Dock layout is wider, sits beside the window controls and marks the active tool with a panel that glides between them
- Plugins that rename or recolor a tab that doesn't exist now get an error, and arranging tabs leaves the ones not listed where they are

#### omp & agent chats

- Voice in omp shows as a live wave: the call panel (`/live`) adds captions of what it hears, and dictation shows the time recorded
- Selecting text in a `/btw` note's answer no longer points the composer at the note (needs the latest omp)

#### Carly

- **Talking to Carly** looks like a conversation: a glass orb that moves with both your voices, and a card with what she heard and what she says

#### iOS & Android

- **Agents from the composer**: hold a chat's composer to see its agents, jump to one or stop them, in place of the Agents and Main buttons
- A folded composer shows what omp is working on and for how long, and a chat's cost is one total, agents included

### Fixed

- Clawdi comes back on screen when its saved spot is no longer visible, such as after unplugging a display
- The account and host popover in the Dock layout sits on the dock instead of floating over it
- AI usage widgets in the Rings and Accounts styles no longer show misaligned labels
- Plugins find your installed tools (such as Homebrew's) when Tern was opened from the Dock or a desktop launcher (macOS and Linux)
- Process lists no longer show 0% CPU for every process right after Tern starts

#### omp & agent chats

- The prompt no longer shifts after you quit omp, including in PowerShell on Windows
- omp's composer bar no longer shows the branch twice after you restart omp
- Code and files an agent streams in are colored from the start instead of flashing or staying plain
- Agent chats on iPhone and Android no longer leave blank gaps under tool calls
- Long lists in omp's `/settings` no longer jump to the top while you scroll

#### Remote

- Remote sessions no longer freeze every few seconds when the host is reachable over more than one network (such as Tailscale)

#### Carly

- Carly no longer keeps listening after you close her or start a new conversation mid-talk
- Carly no longer renames or regroups the wrong tabs, or says she renamed a tab that had closed
- Carly no longer stays silent after promising to tell you when a program finishes

### Removed

#### omp & agent chats

- The Halftone welcome intro; chats that used it open with a random one

## 0.9.36

### Added

#### omp & agent chats

- **Draft editor**: ⌃G (Ctrl+G), or the expand button at the top right of a draft that runs past a line, opens the omp composer's draft in a full-size Markdown editor; Esc puts the edited text back in the composer, the caret where you left it
- Attachments in the draft editor show as tokens that delete whole (hover a picture's to preview it), a strip along the bottom lists them (a removed one dimmed, a click puts it back), pasted text expands in place, and pictures or files pasted or dropped in are attached

### Changed

#### omp & agent chats

- A long draft in the omp composer scrolls after 12 lines, or sooner in a short pane, with a light scrollbar showing there is more, so the transcript, the model chip and the welcome stay in view

### Fixed

- A PowerShell prompt rewraps when its pane narrows instead of being cut off at the new width

#### Windows

- Tern no longer crashes over and over when opening a terminal while `PATHEXT` has an empty entry (such as a trailing `;`)
- New terminals that inherit their environment pick up Windows user and system environment changes without restarting Tern

## 0.9.35

### Added

- **Welcome intro**: new omp chats open with a short animation across the pane, a different one each time (Settings › Appearance › Programs › Welcome intro)
- **Sliding tabs**: in the Tiles layout, switching tabs slides the next one into view, and a three-finger swipe follows your fingers (Settings › Appearance › Slide between tabs)
- **Dock layout** (Settings › Appearance › Layout): terminals fill the window, and one bar at the bottom holds your tabs, a command field and notifications, with menus and panels opening out of it
- Plugins can react to clicks outside what they show (`actions.outside`) and put a search field on their settings page (`slot = "search"`)

#### omp & agent chats

- **Annotate pasted images**: click an image you pasted into omp to draw, add text, arrows and shapes, crop it or pixelate secrets before sending
- Running Claude Code, Codex or Copilot in a terminal for the first time asks whether to open it in Tern's chat or the agent's own interface (Settings › Agents › ACP chats)

### Changed

- **At the edge of a tab** (Settings › General): moving focus past a tab's edge can stay put, go to the next tab or wrap around. It replaces Move focus past the edge to the next tab; if you had that on, it goes back to Stay
- New blocks fill a tab in neat rows and columns
- Chat width (Settings › Appearance › Programs, formerly Spine width) now applies to the Reader chat style too; a width you set before goes back to Standard
- Cleaner look for the palette, pickers and dialogs
- Switching tabs is faster, especially to tabs with agent chats

#### omp & agent chats

- Clicking away from a `/btw` note you're replying to goes back to replying in the chat
- Long code blocks use less CPU and stream and scroll smoothly, even with a screen reader running
- The agent tray's dots keep the same order as its cards

#### macOS

- Accessibility tools and agents see Tern's whole window right away, and Tern stops using CPU for them once they're done

### Fixed

- The desktop pet animates smoothly again and keeps better track of agents, subagents and model providers
- Notebook shell commands no longer print out of order
- Clicking into a text field that already has focus, such as the Settings search, shows the caret right away

#### omp & agent chats

- omp's `/settings` works better from the keyboard: the focused section stays visible, and the search field selects, copies and pastes like any text field (search needs the latest omp)
- Claude Code and Codex chats no longer show their branch twice

## 0.9.34

### Added

- **Report an issue or performance problem** (palette): send feedback, a screenshot or a short performance recording to the Tern team from Tern
- **Tab cards**: rest the pointer on a tab to see its panes and their CPU and memory use
- **omp**: `/fork window` opens the fork in a new tab, and the composer bar shows the branch, its changes and its pull request

### Changed

- Smoother and lighter on power while output streams in or the desktop pet rests

### Fixed

- Find no longer leaves blank lines above a match in long output
- Restarting the session daemon no longer closes busy sessions, and after an update it keeps your programs running
- Several omp chat fixes: long questions keep their buttons, replies to `/btw` notes stay in view, and ssh panes show the right branch
- Tern no longer stutters on macOS while the Mac is busy

## 0.9.33

### Added

- **Pane recording**: record what a terminal pane shows (Record pane in the palette or the pane menu), pause when you need to, and get a link to share when you stop (signed in to Stencil)

### Changed

- **Web pages in the canvas**: browser blocks and file previews move, fade and zoom with their block like the rest of the canvas (macOS)
- Busy terminals use less CPU: heavy output with colors, accents or images draws faster

#### omp & agent chats

- Scrolling past Mermaid diagrams no longer stutters while they draw
- The agents tray shows agents waiting on their subagents apart from the ones still working

### Fixed

- Menus, popups and floating panes no longer get hidden behind web pages
- A pane printing huge amounts of output no longer disconnects its window or stalls its other panes
- Pasting after omp or another program quit unexpectedly pastes your text instead of garbled characters

#### Linux

- Shortcuts such as Ctrl+X no longer type their letter instead of running when an input method such as IBus is on

## 0.9.32

### Added

- **Ask every time**: new tabs and splits can open a chooser listing every kind of block, so you pick a terminal, agent, browser, note or any other block each time (Settings › General › New tabs and splits open)
- `tern reopen` brings back a window whose tabs were still running with nothing showing them

#### Plugins

- Plugin blocks can let you drag items to reorder a list or move them between lists, with touch and hold on phones

### Fixed

- Tern no longer loses your main window's tabs after an update or a quick restart: windows whose tabs were still running come back
- Tabs and splits opened at the same moment, by scripts, agents or you, are no longer lost

#### omp & agent chats

- The agent hub shows every agent's model, whatever the length of its name

#### Browser blocks

- Japanese, Chinese, Korean and other input methods, accented letters and the emoji picker work in web pages on macOS

#### macOS

- Programs running in Tern keep the permissions you gave Tern, such as Accessibility, after Tern updates or restarts

#### Linux

- Tern's window is no longer blank on Wayland with Intel graphics

#### Windows

- Fewer freezes and blank screens while Tern draws a lot of output

#### iOS & Android

- omp chats stay readable on a phone that hasn't updated yet, instead of filling up with every agent and background job
- omp panels such as /session are no longer see-through on Android

#### Plugins

- A plugin that handles `tern open` itself no longer has Tern open the file as well
- Plugins load reliably in hidden windows and on a busy machine

## 0.9.31

### Added

- **Fuller menu bar**: File, Shell and View menus for tabs, splits, zoom and Find on macOS, also on Windows with Settings › Appearance › System title bar on; menu shortcuts work on Linux

### Changed

- **Smoother with long sessions**: searching, scrolling and resizing stay fluid over very long scrollbacks, and streaming output and omp chats use less CPU
- Text appearing for the first time, such as in a new window or a tab you switch to, no longer stutters on macOS
- Tern no longer pauses while it saves your sessions in the background, and a stalled local or remote session no longer freezes the window

### Fixed

- Esc reliably closes popovers and other overlays without the key also reaching the terminal

## 0.9.30

### Added

- Moving focus past the window's edge from a block along it can select the previous or next tab (Settings › General › Move focus past the edge to the next tab)
- Turn off Settings › General › Move focus left into Files to keep ⌥⌘← (Ctrl+Alt+Shift+←) on your blocks at the window's left edge

#### Browser blocks

- **Instant pages**: a page you've opened before shows at once while it loads, and one you closed in the last 3 minutes comes back without reloading

#### omp & agent chats

- **Pick a command's output**: in a bash card or the Background jobs sheet, click any step of a command to see the output it writes (its pipe, its file or its share of the output); the running step is marked, and until you pick one the view follows whatever is writing
- Hovering a thought shows a Copy button that copies its text, folded or not

#### Plugins

- Installing a plugin from git shows the commit it installed and records the repository and commit in the plugin's folder
- `cx.settings:reset(chord)` gives a shortcut back its default bindings

#### iOS & Android

- **Attach from the +**: the + beside the model in a chat's composer attaches from Photo Library, Take Photo or Choose Files, in place of the image button

### Changed

- A text selection you start in a pane stays in that pane when you drag past its edge
- Frames take less time to draw: large outlines, solid backgrounds and images use less GPU time, Direct3D 11 and OpenGL do less work per frame, and so does an omp chat's agents tray once it settles

#### Parked panes

- **Parked panes as a table**: ⌃⇧↑ (Ctrl+Shift+↑) deals parked panes into columns by what they need from you: needs you, done, failed, working, idle. An agent's card shows where its plan stands, what it is doing or waiting on, its recent tool calls, how full its context is, and the folders it edited with the lines it added and removed
- The selected card, or the one under the pointer, previews its pane's latest output at full size (an agent's newest messages) as a see-through ghost in the room under the cards
- ↓↑ step through the cards and →← through the columns, ⏎ brings the selected pane back and Esc puts them away; ↑ no longer brings a card back and ↓ no longer closes them

#### Browser blocks

- Pages open sooner: ABKit starts with Tern and keeps a page ready, resting the pointer on a link or typing an address starts connecting to the site, and new frames reach the screen without waiting on the rest of the window
- ABKit runs one process per page instead of one per site the page visits, and a closed page's process ends with it (3 minutes later while the page is kept to reopen)
- An ABKit too old for this Tern is set aside for the system's engine until it updates

#### omp & agent chats

- A link that resumes an omp session on another host, or from a file outside omp's sessions folder, asks before it opens the session in a new tab
- A picture pasted into omp goes as it was copied (JPEG, GIF, WebP) instead of as a much larger PNG, so photos send sooner from a phone
- Web search sources show as a grid of cards; a search without an answer shows each page's excerpt in its card once you unfold the search, instead of as loose text under every source
- Commands that send output to `/dev/null` show an icon for the silenced stream (stdout, stderr or both), as omp's terminal does, instead of the 🔇 emoji
- While you view a subagent, ← again on the agents tray's MAIN bar takes you back to the main session, as ⏎ does
- In the Reader chat style, the description of each file in an edit reads as prose instead of code

#### Plugins

- `tern plugin install` and Settings › Plugins warn when a source is plain `http://`, which anyone on the network can alter

#### Remote

- A Connect from mobile code opened from a link or the camera asks before it trusts the computer's key and connects; a phone asks in the scanner's Pair card
- Signing in to a host with a security key needs a touch of the key, as ssh does, and the `authorized_keys` options `no-touch-required` and `verify-required` are honored

#### macOS

- **Tab limits without a VM**: a tab with vCPU or RAM limits runs your own shell and tools on your Mac instead of in a Linux VM. Once you allow Tern's limits helper in Login Items (the tab menu offers it), the kernel holds each of the tab's programs to the limits; until then Tern pauses them briefly to hold the vCPU limit and ends the largest when they go over the RAM limit

### Fixed

- Typing, pasting and resizing no longer freeze the window while the session daemon is busy or stops responding
- An update or Restart session daemon (palette and menu bar) no longer ends your programs when the daemon can't keep them running, such as on Windows: Tern says why and asks first
- A window that falls too far behind on output reconnects instead of letting memory grow, and other windows keep receiving output
- Closing a tab or session asks to save files with unsaved changes, as closing the block does, instead of discarding them; choosing Save for a new file on a remote host or in the web client no longer closes it unsaved
- Drag selections stay on the text you pressed as terminal output scrolls, and live updates no longer clear selections in scrollback
- Tern stays responsive and notices when a program exits after closing its terminal output (macOS and Linux)
- A new split or tab no longer sometimes starts with a stray `%` line above zsh's first prompt
- Keys typed while the hosts popover is open no longer go to the terminal behind it
- `tree` and `eza --tree` on a folder of more than 5,000 entries show the top of the tree instead of an empty block, and count directories when the output doesn't
- The find bar in a file no longer disappears or flips between top and bottom as you type: it moves to the bottom-right only while it would cover the current match
- The toolbar's line number follows the caret after a Markdown file switches to Source
- In Markdown files, Ctrl-click opens a link and Ctrl shortcuts for lists, headings and code blocks work (Windows and Linux)
- Developer tools take their shortcuts, such as Ctrl+Shift+C to pick an element, on Ctrl instead of the Super key (Windows and Linux)
- Reverting a stylesheet in developer tools' Changes shows the original again in Sources, instead of sometimes keeping the edit there
- Content inside a pane no longer stays out of date until the next repaint when the pane changes at the same moment
- A window keeps its last frame on screen when the GPU runs out of memory for the next one (macOS and iOS)
- Backdrop blurs and effects drawn with OpenGL (Linux, and Android without Vulkan) no longer pull in wrong colors from past their edges
- Labels and icons in several buttons, such as an omp chat's Submit and the agents tray's MAIN bar, no longer sit a few pixels off center

#### Security

- `sudo tern remote install` no longer has the system service run as root a Tern another user could change (such as `~/.local/bin/tern`): it runs a copy in `/usr/local/lib/tern-remote` (Linux) or `/Library/Application Support/Tern` (macOS); `tern remote doctor` warns about a service installed before, which installing again moves over
- A program you let receive files (`kitten transfer`) can be sent only the files you approved, no longer any other file it asks for
- Other users of the machine can no longer take or fake the files and links a second `tern` hands to the running one (Linux)
- A kitty graphics image sent as a file or shared memory object of more than 400 MB is refused instead of read into memory
- Password fields, such as the self-hosted API key in Settings › Hosts, show dots instead of what is typed, and Copy and Cut leave their text alone

#### Parked panes

- Cards no longer come up blank after Tern restarts, or show an agent's chat empty but for its composer after the agent started or ended a turn while parked

#### Browser blocks

- Opening a page no longer sometimes waits 2 seconds or more on "Loading…" or fails with "WebKit encountered an internal error" (macOS)
- Pages in many languages, such as wikipedia.org, no longer take 3 seconds or more to appear (macOS)
- Pages show their own cursors, such as the pointing hand over links and the text cursor over text, instead of switching back to the arrow as the pointer moves (macOS)

#### Git & Review changes

- On a Windows host attached from a Mac or a browser tab, Git blocks and Review changes find the repository from PowerShell and Git Bash alike, and Review's Ask agent reaches the agent already working there instead of starting another
- Staging, selecting or marking files reviewed in Files › Changes, a Git block's file list or Review changes no longer scrolls the list back to the top
- Expanding or collapsing folders in Files no longer doubles a folder's Git dot or hides a modified file's dot

#### omp & agent chats

- Find (⌘F) in a chat scrolls to a match far down a long message instead of stopping at the message's top, and scrolling no longer stops working after Find jumps to a match or a table's selected row comes into view
- Selecting text across a long agent chat no longer stutters while you drag, or slows scrolling and live updates until you clear it
- An omp question sends on one Enter instead of stopping at its Other answer first
- Resuming an omp session in cmd.exe, or another shell Tern has no quoting rules for, no longer types the file in quotes the shell doesn't read

#### Plugins

- A plugin is no longer stopped for running too long when it was the machine, not the plugin, that was slow
- `cx.procs` returns processes as they are after the call, no longer as of the sample before

#### Carly

- A tab Carly titled after its program when reorganizing tabs (such as Claude Code) no longer keeps that title after the program quits or another block takes focus
- Undoing a shortcut change with Carly gives the shortcut back its default instead of leaving it unbound or pinned to a copy of today's default

#### macOS

- The keyboard no longer freezes now and then: Tern hides macOS's caret badges in its own windows, leaving the setting alone for other apps
- A new terminal on a busy Mac no longer sometimes opens blank, its shell stuck before the first prompt
- Tern no longer occasionally freezes while several terminals open and close at the same moment
- Opening a cloud-only iCloud Drive, Desktop & Documents, Google Drive or Dropbox file in a pane downloads it instead of failing with "Resource deadlock avoided", locally and over Tern Remote (run `tern remote install` again to update a remote service installed before)

#### Linux

- A large paste from another Tern on Wayland is no longer cut short
- Start at login, turned on in Settings › Sessions, works again
- A window you close for good no longer sometimes leaves its shells running for a later launch to reopen

#### iOS & Android

- Paste from Tern's menus and Terminal Actions on iPhone and iPad no longer does nothing when the copy was made in another app a while ago: the system's Paste button shows, and a tap pastes
- Holding a finger anywhere on a chat's composer offers Paste instead of the pane's menu or nothing
- Pictures copied in Safari or Photos paste as pictures on iPhone and iPad, no longer as links or not at all (WebP, HEIC), and pictures copied in other apps paste on Android
- Keys typed while a sheet is open on a phone no longer go to the terminal behind it
- Newly opened overlays no longer appear behind a pane
- The first tap on a newly opened merge card applies your choice
- Tern runs without page-size compatibility mode on Android devices that use 16 KiB memory pages

### Removed

#### Parked panes

- Dragging cards to reorder them: the table sorts cards by what they need from you

## 0.9.29

### Added

- **Show/hide widget bar** (⌘J; Ctrl+Alt+Shift+J on Windows and Linux) puts the widget bar away and brings it back with its widgets; also in View › Hide Widget Bar and the bar's right-click menu

#### Review changes

- **Review comments**: comment on a line or a range (select it and press C, or click a line's +); comments stay with their lines as the file changes, and across restarts
- **Review a branch or commit**: switch Review changes to the checked-out branch, its pull request or a recent commit, or open any commit or branch from a git block's Review commit and Review branch
- **Ask agent** about the lines you picked: your question goes with the file and change to the repository's agent, starting one if needed; Send comments to agent hands it every comment as one review
- Mark files reviewed (V, or the check before a file); a file whose changes change again loses its mark

#### omp & agent chats

- **Copy link to session** (⌥⇧⌘C; Ctrl+Alt+Shift+C on Windows and Linux) in an omp chat's or tab's right-click menu: the link brings you back to that chat later, or resumes its session once the block has closed
- Agents tray setting (Settings › Appearance › Programs): turn it off to get back the "N agents running" counters over the composer

#### Plugins

- `tern.ui.md(text, opts)` code blocks: `cwd` sets where Run runs, `run = false` turns Run off, `icons = true` shows Run and Copy as icons, `head = "always"` keeps the head shown
- `canvas_resized` event: a split the user drags in a plugin's canvas keeps its sizes, which `cx.canvas:get` reads and a recreated canvas keeps
- `cx.canvas:reveal(pane, { heading = … })` scrolls a canvas to a Markdown heading

### Fixed

- lazygit's commit graph, and others drawn with kitty's branch symbols, no longer show empty boxes in place of their lines and commit circles
- Markdown files, omp chats and `tern.ui.md` views draw README HTML as GitHub does: centered logos and headings, linked badges, `<img>`, `<picture>`, tables and collapsible `<details>`
- Images in Markdown files load from the web and from `/`-rooted repository paths, SVG badges such as shields.io show their text, and `#gh-dark-mode-only` or `#gh-light-mode-only` images show only in that appearance
- `#heading` links scroll to the heading GitHub's anchor names would, repeated and emoji headings included, in Markdown files, chats and plugin views; `guide.md#setup` opens that file there
- Content that scales into place, such as an omp chat after a rewind (Esc Esc), no longer stays blurry until you scroll
- Screenshots and the theme switch no longer show an outdated picture of a pane
- Menus on Windows and Linux say Reveal in File Explorer and Reveal in File Manager, not Reveal in Finder

#### omp & agent chats

- Copying a selection in an omp chat copies its Markdown, so pasting into the prompt keeps headings, list markers, links and code fences
- In the Spine chat style, the agents tray no longer shows through the composer over its prompt and attachment chips

#### Plugins

- A block opened `over` a pane puts that pane back however it closes (⌘W, the tab's ×, `cx.layout:close`, `tern close`, another window); closing the tab closes both, and Reopen Closed Tab restores them

#### Linux

- Tern's windows no longer stay black on some systems since 0.9.28: when the chosen graphics API can't draw into the window, Tern switches to the other one
- Reveal in File Manager no longer freezes Tern while the file manager starts, selects files whose names contain `#` or `%`, and no longer needs `gdbus`

#### iOS & Android

- On a phone, a code block's Run and Copy always show

## 0.9.28

### Breaking Changes

- `STENCIL_GPU_API` replaces `WGPU_BACKEND` for picking the graphics API (`d3d11`, `vulkan`, `gl`); `dx12` is gone

### Added

- **Change rail**: a rail beside a file marks its changes, find matches and where you are; click a mark to glide there, drag to scroll
- **Frame rate limit**: cap Tern at 120, 60 or 30 fps to save power (Settings › Advanced › Rendering › Frame rate)
- `tern record` records your window's session, scrollback and input included, until `tern record stop`, so a slowdown can be replayed and measured; it keeps every key typed, passwords too
- Close empty sessions (Settings › Sessions › Closing): a session closes along with its last tab
- Click a count under Unstaged or Staged (such as “5 modified”) to list only those files; Stage all and Unstage all then act on just them
- Backspace or Delete in an empty Markdown table row removes the row
- Carly can read and change a remote host's settings when you ask

#### omp & agent chats

- **Agents and jobs tray**: omp's running subagents and background jobs show as cards over the composer; press ←← on an empty draft or click their dots to browse them, ⏎ to open, right-click to stop or dismiss

#### Plugins

- Plugin style sheets support `overscroll-behavior-x` and `-y`, `grid-auto-rows`, `grid-auto-columns`, `grid-auto-flow`, the `grid` shorthand and `fit-content()` tracks

### Changed

- **Graphics**: Tern draws with each system's own graphics API: Metal on macOS and iOS (less CPU per frame), Direct3D 11 on Windows, Vulkan or OpenGL on Linux, Android and Windows PCs without Direct3D 11
- The window opens sooner after the first launch on Vulkan, OpenGL and iOS
- Far less CPU while output streams on 120 and 165 Hz displays
- Git diffs scroll with the change rail instead of a second scrollbar
- Jumping to the next or previous change in a file glides there
- Unfocused panes dim less by default; set how much in Settings › Appearance › Panes › Dim unfocused panes
- The focus line slides to the newly focused split pane again, by click or keys

#### Tabs

- Switching to a long agent chat no longer freezes the window: chats get ready in the background and fade in
- New tabs open right of the current tab; the tab bar's + still adds them last
- While + shows the block list, clicking it opens a terminal tab instead of closing the list
- The open tab stands out more from a hovered one

#### Remote

- Updating a host that runs Tern's system service (Settings › Hosts, `tern remote update HOST`) no longer opens a `sudo` tab on it, once the host runs this release

#### omp & agent chats

- **Questions in the chat**: omp's questions show as one card at the end of the chat instead of tabs over the composer; click an option to answer, Esc or Shift+Tab to move between it and the composer
- The page omp browses shows as a corner card in other tabs only while omp works in it; your own browser blocks stay in their tab
- The model switcher's text and rows are a little larger

#### iOS & Android

- Scrolling and animations use less GPU memory

### Fixed

- Delete in an empty Markdown table cell no longer shifts the rest of the row into the wrong columns
- Tern no longer hangs on "Waiting for the session daemon" after an update: within 30 seconds it restarts your sessions, keeping panes and agent chats; running programs end (macOS and Linux)
- Expanding a running bash command no longer blanks its output
- Closing the quick terminal's last tab hides it again instead of showing "No terminals open"
- Notices with a button (such as Undo) no longer wrap their title and leave a gap beside it
- An expanded browser picture in picture (⇧⌘↵) fills its card with the page
- Python's interactive prompt, `sqlite3` and `lua` no longer show the password lock cursor or turn on Secure Keyboard Entry

#### macOS

- Typing no longer lags while the Mac is busy if Tern's background items are off

#### omp & agent chats

- Moving the caret in the composer no longer breaks a word at the caret onto the next line
- A draft ending in an empty line keeps that line wherever the caret is
- The model switcher's thinking level and provider sit on one line, centered in their chip
- The model switcher (⌥P) opens over the composer instead of shrinking when there's little room
- Browser blocks omp used work normally again after omp quits or crashes
- Long agent chats scroll more smoothly while output streams
- Carly's glow fades when you send your own message to the agent

#### iOS & Android

- Tab contents no longer get left behind when you swipe the sidebar open or closed

## 0.9.27

### Added

- **User guide**: Help & documentation now covers everyday use, from tabs and Git to agents, remote hosts and phones
- Syntax highlighting for Laravel Blade templates

#### omp & agent chats

- Send selection to agent (⌥⌘L, Ctrl+Alt+Shift+L) works in Git diffs

#### Plugins

- **Layout transitions**: plugin views and canvases can animate updates, with cards gliding to their new place and fading in and out
- Plugin widget hover cards can hold labels, links and buttons, like Tern's own

#### Remote

- Open in Default App works on remote files, opening a local copy

#### iOS & Android

- The key row (esc, tab, ctrl, arrows) shows in omp chats too

### Changed

- Explain with AI follows the project's `AGENTS.md` and has a Copy button
- Widget bar meters keep a steady width, so the bar no longer jumps as numbers change

#### Remote

- A changed host key error shows the new fingerprint and the `tern remote trust` command that accepts it

#### Carly

- Carly's voice can use your own realtime server (omp's `live.endpoint`) instead of a ChatGPT sign-in (needs an omp update)

#### iOS & Android

- Bars, sheets and the chat composer are opaque instead of frosted on Android, for smoother scrolling

### Fixed

- The pane drag grip no longer covers the first line of terminal text
- The Git panel shows Linux and Windows shortcuts instead of macOS ones, and follows your key bindings
- Auto-hidden vertical tabs widened by a plugin no longer hide while you point at them
- Launching Tern no longer does nothing when the running Tern hung or lost its window (Linux and Windows)
- `tern restart` closes a hung Tern window instead of reporting it restarted
- Live tables and multi-line progress bars no longer make the pane jump a row

#### Browser blocks

- A crashed page reloads itself instead of freezing the block

#### Canvas blocks

- Canvas text exported as SVG keeps its font in other apps

#### Remote

- `tern remote setup` and Set it up over SSH no longer fail on Mac hosts

#### macOS

- Option+5 to 9 type `|`, brackets and braces on German and other non-U.S. layouts instead of switching tabs

#### Linux

- Start at login works again
- Clicking Open on a notification brings Tern forward again, and notifications leave no processes behind

#### Windows

- Video and audio previews in files and chats play instead of showing an error

#### iOS & Android

- Saved hosts can be forgotten while disconnected, and a host whose key changed offers Trust new key…
- Add note shows again after picking an answer to an omp question
- Tapping Submit mid-word no longer drops the word, which left one-word passwords empty
- Flick scrolling in terminals and chats no longer skips frames on 120 Hz screens

## 0.9.26

### Added

#### Plugins

- `diff` elements take `wrap = false` to scroll long lines sideways instead of wrapping

### Changed

- **Up to 2× more efficient GPU rendering**: smoother scrolling and effects, less battery drain

#### omp & agent chats

- Long chats no longer stutter on a click, a tab switch or the phone keyboard opening

#### iOS & Android

- Smoother scrolling and animations on Android

### Fixed

#### omp & agent chats

- Wrap lines in omp's git app toggles wrapping again (needs an omp update)

## 0.9.25

### Added

- Pictures in a chat reply's or notebook's Markdown open large on a click, as screenshots and SVG figures do, and HTML `<img>` tags show as pictures at the `width` and `height` they ask for

### Changed

- Picker UI now keeps its height stable when switching scopes or tabs
- Picker level items can display an icon instead of a text label
- Clicking the file a git block's diff already shows closes the diff, back to the commit list
- Scrolling a file or a glimpse is smoother, and opening or closing a glimpse from Files responds faster
- Tern does less work while idle: theme files are watched instead of rechecked several times a second, and the system stats widgets read network traffic far faster

#### omp & agent chats

- **Model switcher** (⌥P): opens upward from the composer with the search in the list's top row, a rail of provider logos to narrow the list (⇥), a thinking slider (← →) that runs hotter and livelier up to fire on the top level, applied with the model you pick, and the Task / Main switch as an icon in its corner
- **Plan review**: double-click the plan to edit it in place, select text to comment on it in the margin (Refine sends your comments), and decide from one rounded bar like the composer's: an Approve button whose ▾ holds the other ways to approve, the model that runs the plan as a chip, and Save, which now keeps the review open. The sheet is wider and shows tables in full

### Fixed

- The "Changed on disk" bar no longer appears without a real conflict, such as when the file on disk already matches your text or after a reconnect
- Video and audio files play again in file views and chat previews instead of loading forever
- Clicking a download link in a web page no longer replaces the page with an error, and on Windows a site's own 404 or error page shows instead of Tern's error card
- Video, audio and PDF previews come back on their own after the page crashes, and a link a page can't open no longer closes the page
- `sudo`'s password prompt draws the lock cursor and, on macOS, turns on Secure Keyboard Entry, as `ssh` and `read -s` already did

#### Canvas blocks

- Content copied from Freeform pastes into a canvas block as editable strokes and shapes, not as one flat picture

#### omp & agent chats

- The `/` and `@` suggestions list no longer stays on screen after you click into another pane or switch to another app

### Removed

- The git diff's "One change at a time" view (its toolbar button and `V`): a diff always shows all its changes one after another

## 0.9.24

### Added

- **Live web pages in chats**: pages omp embeds are interactive; click to use one, Esc to go back
- Markdown shows HTML `<img>` tags as images at their `width` and `height`

#### Linux

- **Middle-click paste** of the primary selection, following your desktop's setting (Settings › General › Selection)

#### Plugins

- **Chat blocks**: `chat = true` makes a block a chat Tern styles, folds and lists as an agent
- Blocks can sit inline (`mode = "inline"`), take prompts (`send`) and report progress (`cx:status`)
- `tern.process.spawn` runs long-lived programs; `tern.fetch` can stream responses
- All four SDKs can open any program's surface as a chat (`chat`)

### Changed

- Lists in omp's composer are indented with gray bullets, as in the Markdown editor

#### omp & agent chats

- **`/btw` answers inline**: side questions answer in the chat instead of a popup; click to follow up

#### macOS

- A lock in the pane's corner shows while Secure Keyboard Entry is on; click it for settings

### Fixed

- Right-click menus work in web pages again (macOS and Windows)
- Web pages keep up with scrolling, dragging and hovering

#### macOS

- Clipboard, undo and Mac editing keys work in web pages
- Inspect Element opens the Web Inspector

### Removed

#### macOS

- Toggle Secure Keyboard Entry command and keybind: it turns on by itself at password prompts, and Settings › Keyboard keeps it always on

## 0.9.23

### Changed

#### macOS

- Tern Daemon is gone: programs in Tern use Tern's own permissions, so switch on Tern where you had Tern Daemon

#### Windows

- Web pages run in ABKit's own process, as on macOS, and fall back to WebView2 when ABKit can't run

### Fixed

#### macOS

- Programs in Tern reach your local network again on macOS 26 and earlier
- Web pages recover after ABKit updates or crashes, and fall back to macOS's engine when ABKit can't run

## 0.9.22

### Added

- Plugins: `tern.sha256(data)` hashes binary data

#### Carly

- Carly can look at images on disk

#### macOS

- **macOS permissions guide**: grant Tern and Tern Daemon Local Network, Full Disk Access and Developer Tools in one place (Set up macOS permissions in the palette, or Settings › General)

### Changed

- Widget bar meters show the remote host of the pane you're in (the host needs this version of Tern)
- The tab bar of see-through windows is see-through again, as before 0.9.19
- Tern-managed ABKit takes over the copy a newer omp installs
- Plugins: a `code` block draws no `…` row between two `accent` lines

#### omp & agent chats

- Grep results without context no longer show a `…` row between matches

### Fixed

#### omp & agent chats

- A browser an agent opens no longer stays blank instead of loading its page
- An agent's tab icon no longer loses its green or red while you're in its pane
- The Models sheet keeps the selected provider and category tab in view

## 0.9.21

### Added

- Plugins: `tern.on("reopen")` keeps the wrapper omp runs in (such as `sandbox -k omp`) when a chat reopens after a restart or in a fork

#### omp & agent chats

- **Rich copy and paste in the composer**: copied drafts keep their images; pastes from web pages and documents keep links, lists and formatting

### Changed

#### omp & agent chats

- ⌘A (Ctrl+A) selects your draft, not the whole conversation

### Fixed

- Empty Markdown list items no longer overlap the next line, and copy onto a line of their own
- Mermaid diagrams with a `;` in a message or brackets in a label now draw instead of showing their source

#### omp & agent chats

- Spine style: task lists no longer show a dot before each checkbox
- A blank band no longer grows above the composer each time omp restarts in a pane

## 0.9.20

### Fixed

- Tiles: a hidden sidebar no longer leaves a dark square over the top bar
- Pasting, dropping and file links in omp on a remote Windows host no longer fail

#### omp & agent chats

- omp's /settings window sits on frosted glass
- omp's /settings lists pages by name in Console and Spine styles

## 0.9.19

### Added

- **Review changes**: click the Branch widget to step through your unstaged or staged changes over the tab (↓ ↑ by line, ⌃↓ ⌃↑ by change)
- **nushell integration**: blocks, command lenses, the native prompt and `ssh` in `nu`, with nothing to set up
- **Remote file transfer**: drop files onto a remote host's folder in Files, or use Upload Files… and Download; `tern upload` and `tern download` in its terminals
- **Hosts from your computer**: after connecting to a computer, Settings › Hosts lists the hosts saved on it to connect with one tap; lock a host to keep it to that computer
- **Switch host window…**: show any window of a remote host in this window
- **Send selection to agent** (⌥⌘L, Ctrl+Alt+Shift+L): put selected file text into an agent's prompt with its path and lines
- **Tern-managed ovnfs and ABKit**: install them from the palette or Settings › General and Tern keeps them up to date
- **Version widget**: shows Tern's version, and the next one once an update is ready
- Move pane to window… and Move tab to window… move running terminals, or a whole tab, to another window
- `tern copy` copies to the clipboard of the machine you sit at, even from a remote host or over ssh; `pbcopy` too on remote macOS and Linux hosts
- Word documents (`.docx`) open as documents instead of hex
- Turn off notices about unreachable remote hosts (Settings › Hosts › Connection notices), or mute one host with its bell
- Dim unfocused panes setting (Settings › Appearance › Panes)
- Hover a link to see where it leads
- `TERN_ENV_CAPTURE=1` marks the background shell Tern reads your environment from, so startup files can skip prompt-only steps
- Number side tabs across sessions (Settings › Appearance), so ⌘1–⌘9 always mean the same tab
- Disconnect a remote host from the host switcher with × or ⇧⌘⌫ (Ctrl+Shift+Backspace)
- Plugins: CSS `float` and `clear`, and widget bar widgets from a plugin's host half (`tern.chrome.widget`)

#### omp & agent chats

- **Pull request in the chat**: omp's composer bar links the branch's pull request (needs `gh`)
- omp's composer bar shows the chat's omp profile
- Spine width setting (Settings › Appearance › Programs), up to the full pane

#### Tabs

- **Reopen closed tab** (⌥⇧⌘T, Ctrl+Alt+Shift+U): brings back your last closed tab with its splits, name and color; the palette lists recently closed ones

#### iOS & Android

- **Attach photos to omp**: add a photo or screenshot to an omp prompt, even when omp runs on your computer
- **Custom keys above the keyboard**: add chords and sequences such as ctrl+b>% (Settings › Keyboard › Key row)
- ⇥ and ⇤ above the keyboard nest and un-nest Markdown list items
- The Hosts page lists saved hosts that aren't connected

### Changed

- Thicken text and Cell width now also apply to file blocks, command lenses and code in agent chats
- Splits and new panes show your powerlevel10k prompt instantly
- ⌥⌘ arrows return to the pane you came from; ⌥⌘← at the left edge moves into Files

#### omp & agent chats

- Code in omp chats wraps instead of scrolling sideways (Settings › Appearance › Programs › Wrap code)
- omp's /settings opens over its pane (Settings › Appearance › Programs › omp settings puts it back beside the chat)

#### Tabs

- Tabs you pass through stay unread; alerts clear after a second on the tab

### Fixed

- Agent chats started from a shell come back after a restart instead of "[Stopped by SIGTERM]"
- Tern no longer sometimes opens without your sessions after an update or `tern restart`
- Tern no longer keeps the GPU busy while idle
- Select All (⌘A) in a terminal selects all of its text
- Tab titles stay readable on see-through windows over bright desktops
- The background follows the theme again with Reduce Transparency (Windows: Transparency effects off)
- New windows reuse the numbers of closed ones (`$TERN_WINDOW_KEY`)
- The Divided widget bar look no longer garbles widgets while you preview styles
- Database blocks no longer show column headers without their rows
- Plugin views: `colspan` spans columns, `url()` SVGs show their text, and scrolling into a newly loaded page lands

#### omp & agent chats

- Selecting text in long omp chats no longer breaks; ⌘A (Ctrl+A) selects the whole chat
- Esc, or ← twice, on an empty composer returns from a subagent to omp's main session
- ⌘A (Ctrl+A) in omp's pickers selects the search text
- Long advisor and subagent histories scroll smoothly again
- omp's questions can be selected and copied
- Thinking you hid in omp (Ctrl+T) stays hidden while it streams with Expand thoughts on

#### macOS

- Programs in Tern reach your local network again (OrbStack, multipass): macOS asks once to allow Tern Daemon
- Tern no longer freezes when macOS delays its session daemon, and the restart dialog closes right away
- Typing in the Float layout no longer slides the first line under the window controls
- No more flicker after moving the window to an external display
- Panes no longer wake from sleep with blank bottom rows
- A second Tern, such as `tern` typed in a shell, no longer says "Could not set the global hotkey"

#### Windows

- Ctrl+C copies text selected in omp chats and still stops omp with nothing selected (also on Linux)
- omp in WSL shows images instead of "Can't read the file"

#### Linux

- No more black window when a tiling window manager such as Qtile shrinks Tern (X11)
- No more empty extra window or hidden quick terminal in GNOME's window switchers (Wayland)

#### iOS & Android

- iPhone and iPad: no more missing letters or stale screen areas after Tern was in the background
- Android: terminal typing sends each key as you tap (Settings › Keyboard › Input method brings back word-by-word)
- Android: smooth animations and transitions
- The key row shows in landscape, at large display sizes and on tablets
- Settings opens on Android tablets and wide iPad windows
- Carly finds omp installed with npm on Windows computers, and names the computer when omp is missing

## 0.9.18

### Changed

- Remote connections use smaller packets to fit 1280-byte networks

### Fixed

- On macOS, Tern no longer opens with "Ephemeral: No such file or directory" and without your sessions after the Mac restarts
- `tern restart` from a window running without its session daemon (opened "Ephemeral") restarts that window instead of saying Tern isn't running
- Program status reports show progress in panes and command widgets; changed questions and newly blocked subtasks no longer go unnoticed

## 0.9.17

### Breaking Changes

- Plugin stylesheets: `#statusline .sl-plugin` is now `#widgetbar .wg-seg`

### Added

- **Quick terminal**: a global hotkey (Settings › Keyboard › Global hotkeys) brings a terminal over any app, even full-screen ones; ⌘⏎ (Ctrl+Alt+Enter) keeps it as a tab (macOS and Windows; `tern quick` anywhere)
- **Widget bar**: widgets of your choice along the window's foot: directory, branch, system meters, AI usage limits, agents, clock and plugins; hover one for details (palette › Edit widgets…)
- **Tern in the menu bar**: an icon shows running sessions and the ones that need you, even with no window open (macOS menu bar, Windows and KDE trays; Settings › Sessions)
- `tern daemon stop` ends every session and its programs; sessions come back the next time Tern starts
- ovnfs checkouts show as working trees in git blocks and the Refs tab
- Plugins: bar widgets with `tern.chrome.widget`; `conic-gradient()` and `repeating-conic-gradient()` in stylesheets

#### iOS & Android

- **Notifications while Tern is closed**: an agent waiting for you notifies your iPhone; tap to open its pane (Settings › Agents › Notifications)
- **Live Activity**: what your agents are doing, with Allow and Deny, on the iPhone's Lock Screen and Dynamic Island
- Your phone stays quiet while you use the computer and hears about waiting agents a minute after you leave (macOS and Windows hosts)
- Android: notifications for agents that need you and for finished turns, each with its own channel

### Changed

- **Settings window**: Settings (⌘, or the gear at the top right) opens over your terminals with its pages listed down the side; hold a theme to preview it (computers and iPad)
- The status line is now the widget bar, with your segments carried over

#### omp & agent chats

- New chats start with the composer mid-pane; it glides down once you send (Reader chat style)
- Long bash previews follow the line being written or run, with the enclosing loops and ifs pinned on top
- Folded bash runs show one Expand button instead of two

#### macOS

- Half the download and disk size of 0.9.16

### Fixed

- No more crashes when a file open in a pane changes on disk, in another pane or on a remote computer
- No more crashes editing rendered Markdown while composing Japanese, Chinese or Korean text

#### Carly

- Long questions scroll on one line instead of wrapping out of sight
- No empty gap above a message shown on its own
- Stopping the voice while it connects no longer shows an error; a voice that fails to start says why

#### omp & agent chats

- The menu beside a bash command's Raw/Pseudo switch now opens
- Streaming bash commands no longer look dimmed
- The caret in question forms spans the full line height

#### Windows

- No more crashes when Windows runs short of system resources

## 0.9.16

### Added

- **Search in project**: ⇧⌘F (Ctrl+Alt+Shift+F on PCs) searches every file of the pane's project, local or remote
- Forget a saved computer (Settings › Hosts, the palette, or `tern remote forget ADDRESS`) and reorder the hosts list
- Settings › Appearance › Tabs › Scroll over side tabs to switch tabs
- Guides for tmux in Tern and for the phone app

### Changed

- The palette and session picker list sessions most recently used first
- `tern` typed in a shell on macOS and Linux opens its window in the background and returns to the prompt
- On macOS, clicking an inactive Tern only brings it to the front and leaves the cursor where it was

#### iOS & Android

- Fonts in Files › On My iPhone › Tern › Fonts show up in the Font setting
- Settings › Terminal › Autocorrect in chat

### Fixed

- No more crashes when the graphics driver resets (Windows) or the system stalls briefly (Linux with Intel graphics)
- URLs: right-click offers open and copy, double-click selects the whole link, and `www.` and `localhost:<port>` addresses are links
- Find (⌘F) searches native command views, and pressing it again selects the last search term
- Copying rendered Markdown tables and code blocks gives plain text
- Pasting a copied file pastes its path instead of its icon
- Text files reload once a write finishes; local `.html` files open as a page
- Sessions that fail to restore open with a fresh tab; a failed post-update restart says why
- A Tern window whose app died no longer lingers unseen; the next Tern takes over its sessions
- Tern no longer signs you out when it briefly can't read your sign-in
- No more repeated or empty notifications
- bash: prompt marks survive themes that redraw the prompt, and Tab works on macOS's bash 3.2
- Maximized windows reopen maximized
- Smoother scrolling in Settings, notes, chats and large Mermaid diagrams
- Interface fixes: Studio Inbox bell, toasts above dialogs, larger tab close button, dark scrollbars, Float layout tabs, commit box

#### omp & agent chats

- Long chats stay responsive while streaming
- `omp --profile X` colours its pane with that profile's theme again
- Long questions and approvals keep their buttons in view
- omp's browser tools find a Tern window even when the first one is closed
- A reply no longer lands on the shell's command line after omp exits

#### Plugins

- `tern.process.run` processes survive reloads and daemon upgrades; new `tern.on("unload")` hook
- `cx:open` acts in the window that was tapped; block events carry `ev.window`
- `tab_title` renames sidebar tabs; slow timers no longer drop others; `tern plugin link` ignores `.git`

#### Remote

- `ssh` falls back to `xterm-256color` when the computer lacks Tern's terminal type
- Links from a remote pane load through that computer, so its `localhost` works (macOS 14 and later, Linux)
- Pairing no longer hangs, and unreachable computers get an update hint
- Remote Windows paths no longer double their folder

#### macOS

- The session daemon runs as its own background app, "Tern Daemon", and opening Tern always opens a window
- After an update, Tern offers to restart a daemon still running the old app

#### Windows

- `/C:/…` paths open when clicked
- With Git Bash, the Files panel follows the shell's folder
- Ctrl+Shift+V pastes into omp popups

#### Linux

- Screen blocks and computer use work on Hyprland and other Wayland desktops
- File dialogs use the desktop portal; zenity and kdialog are no longer needed
- `xdg-open` works on KDE Plasma

#### iOS & Android

- The keyboard comes back after switching apps, sessions or panes
- Disconnect keeps a computer saved; Forget removes it
- Paste text and screenshots into the chat composer
- Fixed stray link underlines and keyboard pop-ups in chats and plugin blocks

## 0.9.15

### Added

#### iOS & Android

- Swipe a pane under a split tab in the sidebar to Park or Close just that pane

### Changed

- **A finishing pass on the interface**: buttons, tabs, rows and thumbnails across Tern react the moment you point at or press them
- Tern stays more responsive while agents work
- Menus, completion lists, find bars and popovers float on the same glass as the command palette, with shortcuts drawn as keycaps
- The command palette and right-click menus appear instantly, and tooltips show at once as you move between controls
- The focused pane stands out at a glance
- A clicked row shows only its highlight (the focus ring appears when you move with the keyboard), and text fields show focus as a thin accent line
- Light themes: Tiles panes have a visible edge, and Rail's active tab and the tool cards, code blocks and composer in agent chats stand out
- Float layout: the tab bar is a capsule
- Mission Control's thumbnails grow to fill the window
- Agent chats: command output glides open and closed, and new messages appear in place instead of sliding up
- Carly shows the service's message when an answer fails
- The process monitor shows CPU and GPU as bars until there is history to graph

### Fixed

- Closing every tab shows "No terminals open" with a New tab button instead of a blank window
- A shell that exits in the pane you are looking at is reported once instead of twice
- The find bar no longer drifts while you step through matches
- The inbox opens under the bell instead of past the window's edge
- Banners and the inbox no longer cut off a command's exit code and duration
- The command palette no longer repeats a pane's name when it matches its folder
- Settings' page icons no longer wrap onto a second row
- Studio layout: Mission Control keeps clear of the title bar
- What you type to Carly is centered in her bar again

#### omp & agent chats

- An agent's question form looks like a form again instead of terminal text, and scrolls to the field and question tab you are on
- The question form's Review shows each answer under its question instead of squeezing it out
- omp shows a turn's elapsed time once instead of twice

#### iOS & Android

- A tab or pane chosen in the sidebar now shows even after you touched a canvas, a board or a file
- The first tap after swiping a row in the sidebar or in Hosts is no longer ignored
- Tapping the agents chip above a chat's composer opens the agent hub again, and holding it lists the agents
- An autocorrection that completes the word you typed no longer doubles its ending (Android)

## 0.9.14

### Added

#### Plugins

- Stylesheets support `:has()`: style an element by what it holds or what follows it (`.card:has(> img)`, `li:has(+ li.sel)`)
- Views can give a node hold actions (`actions.hold`), which a phone lists when the node is long-pressed, and a `toast` can carry an action button (`action`, `label`)

### Changed

- Find bars in the terminal, notebooks, SQLite and Git share one look, toggles and shortcuts
- Completion lists (shell Tab completion, SQL, notebooks) share one look and say how many more matches they hold back
- Lists and trees across Tern (palette, pickers, Git refs and changes, SQLite structure, notebook contents) all move with ↑↓, PgUp/PgDn, Home/End and type-to-select
- Escape closes one popover, menu or sheet at a time, topmost first
- Relative times ("5m", "2 hours ago") read the same everywhere in Tern
- Dragging tabs, Git refs or notebook cells near the edge of a list scrolls it
- Search and filter fields have a clear button
- The process monitor shows CPU, memory and GPU as cards with their recent history as graphs
- Double-clicking a file in a command's list (such as `git status`) opens it beside the terminal

#### iOS & Android

- **Touch-first phone**: every screen is reworked for fingers, with rows and buttons big enough to hit, sheets that rise from the bottom, haptics, and Undo instead of confirmations
- **The drawer is Home**: your host, a search pill in place of the command palette, what needs you, and every session; swipe a tab to Park or Close it
- **One way back**: Back names where it goes (‹ Changes, ‹ Main), a swipe from the left edge goes back, and holding Back jumps further up
- The top bar shows the tab's title and folder; tap the title to switch panes, tabs and Parked for later, and ⋯ for the pane's and tab's actions
- **New** (+) creates any block in one tap, and **Watch** keeps a pane live in a small card you can drag to a corner
- **Needs you**: the bell lists what waits on you, failed or finished, most urgent first; banners come one at a time, and Carly lives at the foot of the sheet (hold the bell or +)
- A lost connection dims the pane and counts the seconds with Retry, holding the keys you type until the host is back
- Agent approvals can be answered from the notification on the lock screen
- **Terminal by touch**: hold a word to select it with handles, hold blank space for Terminal Actions, tap paths and links to open them, and stop a running command from a button
- A row of keys above the keyboard (esc, tab, ctrl, alt, arrows); hold ↑ for this folder's command history, and Tab completions and Find dock above the keys
- **Hold to act in omp chats**: hold a message, tool row or code block for its actions, including Edit & resend, Retry turn and Fork from here; code, diffs and output open full screen with Find, Run and the diff's unchanged lines, a rewind can be undone, and a Latest pill returns to the live turn
- omp's pickers, panels and questions open as sheets; / and @ list commands and files above the composer (hold a file to peek at it), tapping a model uses it at once, and the model sheet sets the thinking level; Send is a button rather than a keycap hint, and Usage refreshes when you pull it down
- **Subagents**: tap an agent in the Task card to open its chat, named with its status in the top bar; a chip over the composer opens all agents
- **Git**: changes, diffs, history and branches are full pages; swipe a file to stage or discard it, pick lines by their −/+ chips, and commit from a pill at the bottom; hold a file to preview its first change, clone from a URL, GitHub or Gitea into a folder you pick, and undo a merge or a deleted branch from the toast
- **Files** opens as a page at your folder; swipe a row to move, delete or insert its path, and hold it for a preview and every action
- **Files open as pages**: long-press a path for Quick Look; Edit puts Undo and Redo in the top bar, edits save themselves, and find and replace dock above the keyboard
- Images, SVG, 3D models, hex, CSV and Markdown files open in touch viewers: pinch to zoom, tap a byte or a row to inspect it
- **Settings**: switches flip from anywhere on their row, Computers and hosts come first, a host's page counts down to its next reconnect, a scanned pairing code names the computer and its key before it connects, and themes preview live
- SQLite, notebooks, task boards, the process monitor, profiles, the canvas and the browser keep their next action in a pill or dock at your thumb, with swipes on rows and cards

### Fixed

- Corrected selection event triggers in tree views to fire only on actual item changes
- Scrolling Markdown and code in the editor no longer lags or drives CPU up, and typing on Markdown lines full of inline code or on long Rust `impl` lines no longer stutters
- Markdown files no longer crash Tern when their blocks move around (a reload, another window, an undo) or change while you drag a selection
- Copying, undoing and the selection count no longer crash Tern in files with non-Latin text such as Chinese or Russian
- Running out of graphics memory or losing the graphics device no longer crashes Tern
- Tern no longer crashes at launch on slow OpenGL drivers (Linux and Windows)
- Tern no longer crashes when the terminal or SSH session it prints to closes, such as under `tern remote serve` or `tern web serve`
- A file edited from two places at once (another window, a remote host) no longer crashes Tern when the copies fall out of step: Tern reads the file again and shows both versions to choose from
- Dragging a tab while the tab strip changes no longer crashes Tern
- Agent chats and omp sessions on a remote host no longer crash Tern after it reconnects
- In zsh with oh-my-zsh, the native prompt no longer shows a failed command as having succeeded
- A zoomed SQLite plot no longer draws its line or bars outside the chart, and neighbouring axis labels no longer read the same
- The first save of a notebook in a folder now writes its Jupyter checkpoint, so Revert to checkpoint has one to go back to
- With ⌘ held, a path's underline follows it when the pane reflows (such as when a file opens beside it) instead of staying on blank cells

#### Linux

- Tern no longer crashes at launch when libxcb is missing (such as on NixOS): it says which display libraries it could not load
- Tern no longer crashes on Intel graphics under Wayland when showing a frame fails
- A rare crash on X11 when a window was maximized, minimized or made full screen is gone

#### macOS

- `tern remote` hosts on macOS no longer crash now and then when they start the session daemon
- Stopping a profile recording no longer sometimes keeps recording for the full 20 seconds

#### omp & agent chats

- Typing after a full-width space in an agent chat no longer crashes it
- On iPhone, iPad and Android, what you type in the composer no longer disappears while the agent is working

#### Plugins

- `tern.timer` with an infinite or enormous delay raises an error instead of crashing Tern
- A plugin sending many `tern.fetch` requests at once no longer starves Tern of threads and crashes it: at most 16 requests run at a time, the rest wait their turn

## 0.9.13

### Changed

- Tab completion lists file names instead of full paths

### Fixed

- Keys pressed at the close confirmation for a busy tab or window no longer go to the running program
- Markdown tables with long headers no longer squeeze the first column or run off the side

#### omp & agent chats

- Bash commands in Pseudo view no longer squeeze into a narrow column or overlap in narrow panes
- Typing or pasting into a long message no longer freezes Tern

#### iOS & Android

- The extra keys row (esc, ctrl, arrows) no longer disappears after running a command, and tapping output no longer hides the keyboard
- Text in the folded chat composer no longer sits off-center (iPhone)

## 0.9.12

### Added

#### omp & agent chats

- **Shell visualization**: bash runs keep the old segmented run box (command, output, foot) with neutral backgrounds in every state. The visualization is the command segment itself, with no nested panel or header row: a small Raw/Pseudo switch (Pseudo by default) and a menu trigger sit on the first code line, markers hang in the left padding and long lines wrap. The command keeps the plain command's folded preview (`preview: {lines}`, six lines from omp) under "N more lines", which opens a folded tool and otherwise expands in place. Layers, split and Inspect live in the menu; replay controls exist only in the inspector, without an event counter; the run's output segment shows output once. Real completion regions trail for exactly 500ms in their original syntax hues, without delaying execution. Variable notes follow their latest setter and replay moves them back. Ordinary code clicks/drags select text normally, without forced lines; source rows no longer double their line spacing

#### Plugins

- The `shell` kind consumes the shared `ShellVizPresentation` schema; native controls emit ordinary `shell-viz` actions on the shell node

### Changed

- The question before closing a busy block, tab, session or window is Tern's own dialog, so program names keep their Nerd Font icons

#### iOS & Android

- A chat's folded composer rests as a pill clear of the iPhone's rounded corners, and springs open into the full composer when you tap it

### Fixed

- Renewed sign-in credentials are kept while the credential store recovers; failed sign-outs report an error instead of hiding the account
- SSH setup no longer asks you to sign in when a build download fails for another reason

#### omp & agent chats

- Elapsed timers no longer jump forward and backward when output resumes

#### iOS & Android

- Typing on Android no longer crashes Tern
- Enter on the Android keyboard sends a chat's prompt every time, instead of sometimes adding a line break when the keyboard was correcting or finishing the last word

## 0.9.11

### Added

- **Glimpse files**: click a file in the Files pane to view it in a card over your blocks (hover for a quick preview); ↑ ↓ steps through files, Esc closes, double-click or drag it onto a pane or tab to keep it
- **Custom syntax highlighting**: add or replace a language with a `.sublime-syntax` file in Settings › Advanced › Syntaxes folder (restart to apply)
- **Per-host settings**: in a remote tab, each setting shows whether it applies to the host or this device; the host's own (shell, start folder, agents, MCP servers, sharing) save on and apply to the host
- Right-clicking a file path in a terminal offers Open in default app and Reveal in Finder (Show in Explorer on Windows)
- Crash reports are sent automatically to help fix crashes; turn them off in Settings › Advanced › Send crash reports

#### Plugins

- `how = "glimpse"` opens a file or block over the tab until the next click outside it; `tern.route.open` handlers get it for Files pane clicks

### Changed

- **Sign-in is optional**: Tern works without a Stencil account; sign in from the palette (Sign in to Stencil) for updates and Stencil Cloud
- A chat or plugin view that crashes shows a crashed page with Reload (and a dino game) instead of closing Tern
- Clicking a working tree in a git block shows its changes beside the graph, ready to stage and commit; double-click another worktree to open it
- Remote hosts with Update automatically on update themselves when a newer Tern connects
- The palette no longer lists changed files; open them from the Files pane's Changes tab

#### omp & agent chats

- Streaming replies and thoughts type out at a steady pace and SVG figures draw shape by shape, using less CPU in omp (Reduce Motion shows text as it arrives)

### Fixed

- PDFs, images and other binary files reload when they change on disk
- Arrow keys no longer leave unsaved changes in a rendered Markdown file
- Remote sessions no longer slow to a crawl after a few seconds of typing or light output
- Git blocks no longer mix up worktrees that share a folder name
- Turning off the native prompt now also covers chats forked on a remote host
- Markdown tables no longer wrap dates, hashes and other short cells

#### omp & agent chats

- Tern no longer crashes on a chat with an empty tool result, which could make it crash at every launch since 0.9.9
- Agent questions can be answered on iPhone and iPad: tapping or clicking an answer picks it
- Shell variables like `$HOME` in thoughts no longer render as math
- Link tooltips say Ctrl-click instead of ⌘-click on Windows and Linux
- Typing while omp starts no longer scrambles the prompt

#### iOS & Android

- Text fields show the caret as soon as they're focused, and omp's composer shows typing at once with a single caret (iPhone and iPad)

## 0.9.10

### Added

- Right-click a file's toolbar or breadcrumbs to copy a path, reveal it in Finder or Files, open the file in another app, or open a tab or split in a folder

#### iOS & Android

- **Native text selection**: text fields and omp's composer get the system caret, selection handles, magnifier and edit menu

### Changed

- **Lighter on CPU and battery**, especially in idle windows, with Clawdi, and while agents read long files
- **Lighter on memory**, especially with long agent chats, many windows, hidden images and long scrollback
- **Faster remote sessions**: the tab you're viewing loads first, scrollback loads as you scroll, and a dropped connection resumes instead of reloading every tab
- The cursor stops blinking after 10 seconds without typing and starts again when you type, click or return to the window
- Long-running terminals, long agent chats, large notebooks and filtered SQLite tables redraw faster, and resizing a window is smoother

#### Plugins

- Rust SDK: cloning a view node is free, so a plugin can keep its nodes and return them on every render

### Fixed

#### iOS & Android

- A host no longer stays on Reconnecting after Tern sat in the background (iPhone and iPad)
- Picking a keyboard suggestion or autocorrection in omp's composer replaces the misspelled word instead of adding one after it

## 0.9.9

### Added

- Parked panes: drag cards in the ⌃⇧↑ fan (Ctrl+Shift+↑ on PCs) to reorder them

#### omp & agent chats

- `omp stats` shows its dashboard in place of its block; omp's `/stats` opens it in a browser block beside the chat

#### Plugins

- **Form controls**: `select`, `switch`, `slider`, `otp`, `calendar`, `date`, `field` rows and richer `input` fields, each with `variant` looks
- **Menus and navigation**: `menu` buttons with icons, shortcuts, checks and submenus, plus `menubar`, `nav`, `breadcrumb` and `pager`
- **Chat views**: `message`, `attachment`, `avatar`, `avatars`, `trace`, `stacktrace`, `suggestions` and `questions`
- **Layout**: resizable `split` panes, pinned `scroll` areas, `carousel`, `buttons` groups, `empty` states and `skeleton` placeholders
- **Charts**: `chart` draws lines, areas, several series and donuts
- **Interactive tables**: sortable columns, row selection, right-click menus per row, and cells with status dots, icons, badges, sparklines and buttons
- **Buttons**: `button` in Tern's own look, with variants, a small size, keycaps and busy, disabled and toggled states
- **Richer `code` elements**: score shading (`heat`, `wash`), foldable runs (`folds`), an overview strip (`overview`) and a file's own line numbers (`nums`)
- **Panel heads**: icons, a muted line and controls in card and sheet heads, sheet footers, and segmented tabs
- **Stat tiles**: `stats` shows headline numbers as a strip of tiles
- **Sans views**: `font = "sans"` draws a block in the interface font
- **Designing Views**: a plugin docs chapter on views that look like Tern's own without CSS
- Overlays dock as side sheets and bottom drawers; rules draw notes and checkpoint pins
- Citations: numbered chips, source pills or footnotes that show their source on hover
- Tool calls can wait for approval: Allow, Always, Deny or for how long
- `open` in `tern browser` and `cx.browser:call` takes `how` (`beside`, `below`, `over`) to open the page in a split or in place of the block
- Span styles `title` and `pending`

### Changed

- **Smoother animations**: indicators run at your display's full rate again; on battery or in Low Power Mode, pulses and fades update less often
- Browser blocks stay in view, softly blurred, under menus, the palette, dialogs and pane drags instead of going blank

#### Plugins

- Endless animations no longer need `steps()` to save power: Tern paces them on battery
- Everything clickable shows the pointing hand
- HTML buttons and tables look like Tern's own until a stylesheet restyles them
- Stylesheets take whole selectors inside `:is()`, `:where()` and `:not()`
- Content cut to a height limit fades out at the cut

#### Remote

- Connecting is quicker, and reconnecting on the same Wi-Fi goes straight to the host's last direct address
- Hosts reached by endpoint id move from the relay to a direct path once one answers, without dropping the session
- Hosts reached by endpoint id go through Stencil's own relay (`my.omp.sh`) instead of iroh; earlier versions still connect. `tern remote serve` drops `--pkarr` and `--no-iroh` (`--relay none` turns off both) and adds `--relay-ca FILE`

### Fixed

- Buttons, keycaps and badges that faded into their background in some themes are readable
- Your profile picture in the tab bar no longer shows an accent-colored edge
- Scrollbars no longer draw under the cards they scroll past

#### omp & agent chats

- Fixed-width text no longer mixes in a second font
- Search and read results that skip lines scroll sideways as one block
- A folded composer's session name no longer runs under a long usage figure

#### iOS & Android

- Notices over an omp chat no longer stretch down to the composer

#### Plugins

- Provider logos in table cells, card heads and other icon spots no longer spill over the text beside them

## 0.9.8

### Added

- **Chrome and V8 CPU profiles**: open `.cpuprofile` files, local or remote, as flame graphs
- **Tab completion for `tern`** in zsh, bash, fish, PowerShell and xonsh, down to block ids, sessions, plugins and hosts
- **Cloudflare Mesh**: reach remote hosts at their Mesh IP and pair phones over Mesh; `tern remote doctor` checks what Mesh needs
- **Parquet and CSV as tables**: open `.parquet`, `.csv` and `.tsv` files like a database to browse, filter, sort and query them with SQL
- **Grid tuning**: Settings › Appearance › Cell width, and Thicken text on macOS
- **Blocks that end their session**: `--end-on-success` on `tern new session`, `tern new tab` and `tern split`
- `tern remote doctor` names the certificate error when a TLS-inspecting proxy blocks the relay
- Settings › Lenses turns each built-in command lens on or off
- Foldable dependency trees for `cargo tree`, `npm why`, `pnpm why` and `bun why`; `pnpm ls` lists every workspace project
- The listing lens reads `eza --git`, `lsd -l`, `ls -m` and more `ls` formats
- `tern browser` and plugins can open pages hidden (`"show": false`) and let you pick an element on a page (`pick`)
- Settings › Terminal › Scrolling › Scrollbar: Automatic, Always or Never
- Settings › Advanced › omp folder sets which omp folder's themes Tern follows, Termux's included on Android
- Tags close as you type in Markdown, HTML, XML and JSX files

#### Tabs

- **Close several tabs at once**: Shift-click or ⌘-click (Ctrl-click on PCs) to select them
- Drag sessions to reorder them in the vertical tab list, or use Move session up and down (⌥↑ ⌥↓, Alt+↑ Alt+↓ on PCs)
- Folded sessions stay folded across restarts; Collapse all sessions and Expand all sessions are in the palette
- Tabs show a × on hover and on the active tab
- Files dropped on the New tab button (+) open in tabs of their own
- h/j/k/l move through Mission Control and the tab peek
- Icons for many more programs, such as Emacs, tmux, Gemini CLI, kubectl, Terraform, Nix and Zig

#### omp & agent chats

- **Agent notifications**: a system notification when an agent needs you while Tern is in the background, or when a turn ends (Settings › Agents › Notifications)
- **Reply with Selection**: right-click selected chat text to quote it in the composer
- Settings › Programs › Keep composer open stops omp's composer from folding when its pane loses focus

#### Plugins

- **Program icons**: set a program's tab icon in Settings › Appearance › Program icons or with `tern.chrome.program_icon`
- **Blocks over a pane**: `how = "over"` opens a block in a pane's place until it closes
- `tern.files.button` adds buttons to the Files pane header
- `typeahead` keeps what is typed into a field until the program can read it; `closable` skips the close prompt for surface programs (all four SDKs)
- `cx.session:selection()`, the `session_ended` and `float_moved` events, `size` for `cx.layout:float`, and `target`, `dir` and `ratio` for `cx.canvas:open` and `cx:new_block`
- Plugin and theme stylesheets support `@layer`, `accent-color`, `::spelling-error`, the `ch` unit and `data-program` on tab icons

#### macOS

- Browser blocks offer to open a page in your default browser when its passkey or security key sign-in is refused

#### Windows

- **Browser automation**: `tern browser`, agents' browser tools and `cx.browser` drive browser blocks on Windows too

#### iOS & Android

- **Extra keys on Android**: Termux-style ESC, TAB, CTRL, ALT, arrow and paging keys above the keyboard; hardware Ctrl and Alt reach terminals too

#### Canvas blocks

- **Sticky notes**: the Note tool (N); + handles and Tab, ⇧Tab, ⌘↩, ⇧⌘↩ add or jump to neighboring notes
- **Fill styles**: None, Semi, Solid or Pattern for shapes and closed pen strokes (⌥F, ⌥⇧F)
- **Image cropping**: double-click an image or press ↩; Reset Crop undoes it
- **Minimap** and **zoom menu** on the zoom pill, and Back to content when nothing is in view
- **Keyboard navigation**: Tab and ⇧Tab through shapes, ⌘-arrow to the nearest shape, ⌘⇧↓ and ⌘⇧↑ into and out of groups
- **Arrange**: Stretch, Stack, Pack, Unlock All, 15° rotation (⇧. ⇧,) and shortcuts to align, distribute, flip and lock
- Lines with any number of points; Spline › Cubic curves through them
- Bend straight arrows by their middle, and slide arrow labels along them
- Pen strokes that end where they began close into fillable loops
- Copy As and Export As (SVG or PNG) in the right-click menu; ⇧⌘C copies as PNG (Ctrl+Alt+Shift+C on PCs)
- ⇧⌘V pastes in place; ⌘D repeats the last duplicate's offset
- Drag with the Text tool for a wrapping text box; double-click its side bar to fit it to its text
- The style panel changes a box's shape and its label's position
- ⇧ snaps to 15° and draws a straight line on from your last pen stroke; new shapes snap to their neighbors (⌘ to place freely)
- Rotate by dragging just outside a selection's corner
- Double-click with the hand tool to zoom in (⇧ to zoom out)
- Insert image takes several pictures; SVG files and markup paste as pictures; Freeform sticky notes paste as sticky notes

### Changed

- **Long output stays whole**: output folds only past 100,000 lines (Settings › Terminal › Fold output longer than); if you had turned Fold long output off, choose Never
- **New built-in monospace font**: Ioskeley Mono Term, with Nerd Fonts 3.5.1 icons, where SF Mono isn't installed; a Font setting naming Berkeley Mono now needs it installed
- Terminal rows use the font's own line height; Settings › Appearance › Line height still adjusts them, in file blocks too
- With Update automatically off, quitting no longer installs a downloaded update
- Files dropped on a block land like a dragged block: a split at the edges, opened or inserted at the center
- ⌘, (Ctrl+,) and the palette shortcuts close Settings and the palette when pressed again
- Remote hosts reachable several ways connect over whichever answers first
- ⌘[ and ⌘] go back and forward in browser blocks (Alt+← and Alt+→ on PCs)
- The Files pane, file block and canvas block menus match Tern's other menus
- Palette search puts Recent, Open and better-matching commands first, and skips panes that match only scattered letters
- A single-table database opens on its rows
- Closing the current session returns to the one you came from
- Scrolling over a picture in picture scrolls it without focusing it
- The image viewer's wheel zooms at the pointer; drag to pan
- Tab accepts the selected completion and closes the list, as ↵ does
- Imported powerlevel10k prompts show git counts even with gitstatus off; custom VCS hooks no longer run
- HTML in rendered Markdown, chats included, is syntax-colored and edits inline like the text around it

#### omp & agent chats

- Double-click a chat picture to open it in the image viewer
- omp's context panel opens only from the context line and closes on an outside click; Settings › Appearance › Context line hides the line
- Search results mark matches with a muted bar instead of diff-like tints
- Hovering a subagent shows its whole assignment as Markdown (with the next omp release)

#### Plugins

- `pane_created` fires for every kind of block, not only terminals
- Stylesheets no longer accept `-stencil-descendant-animation-delay`; use `animation-delay`

#### Canvas blocks

- **Touch**: one finger scrolls, touch and hold then drag box-selects, touch and hold a shape opens its menu; with Apple Pencil, fingers select and move
- Scrolling, flinging and pinching stay near your content and spring back at the edges
- The wheel scrolls and zooms smoothly; ⌥-wheel (Alt on PCs) zooms, Shift-wheel scrolls sideways (Windows and Linux)
- New canvases start in the Sketch look, whose Solid fills are now solid
- Shapes grow and shrink with their labels; one undo reverts a label edit
- Arrows aim at shape centers; ⌥ pins exactly, ⌘ attaches to nothing
- Click inside an empty shape to select it, a selected group to step in, ⌘-click to select inside a group
- Modifier keys apply mid-drag; ⌥ mid-move drags a copy
- Text, images and rotated shapes keep their proportions when resized
- New keys: H hand, E eraser, ⇧D highlighter, = and - zoom
- Cut then paste puts shapes back in place; repeated pastes step 16 px; cut and duplicate skip locked shapes
- Pasted pictures land in a grid as one undo step, Retina screenshots at their real size
- The right-click menu nests arrange and paint order, and hides what doesn't apply
- Distribute evens gaps, ⌘G ungroups a single group, and locking deselects
- On iPad, the toolbar and style panel grow for touch and shrink for a mouse or trackpad

### Fixed

- Windows reopen on their own display after Restart to Update or a relaunch
- `tern` commands in a pane moved to another window act on that window
- Boards and rendered Markdown keep your place when an agent edits above it
- Rendered Markdown spaces blocks evenly, and no longer turns text after a lone tag such as `<done>` into a code box
- Long paths no longer overflow a file's “Not found” or “Can't read” card
- Narrowing a Tab completion list finds matches past the first 2000 entries
- `dust` output keeps its folder tree
- zsh no longer prints “shift count must be <= $#” after `sudo -v` or a bare `env`
- The pointer is an arrow over mouse-driven programs such as tmux or vim; hold Shift to select text
- PDFs with long metadata open in the PDF viewer, not as text
- The caret and input method text in notes and Markdown files stay on the caret's line, also while resizing
- File blocks' Back and Forward no longer claim ⌃⌘← and ⌃⌘→
- Also attached here lists each machine once
- Switch host (⌃⌘H) retries a host whose first connection failed
- Running out of GPU memory while restoring many windows no longer crashes Tern
- A block that fails to restore is skipped with a notice instead of stopping Tern
- Scrolling long output and tall blocks uses far less GPU time
- `tern remote setup` over SSH with a locked keychain says where to run it
- SDK programs no longer get unknown id errors focusing a field that was just removed

#### omp & agent chats

- omp's composer no longer rewraps when switching Vim modes, nor shows a jagged edge while omp starts
- Text typed into omp's composer while omp starts shows at once (with the next omp release)
- Long intents shimmer as one band
- CJK key/value lists and tables no longer overlap or clip
- `file://` addresses are links in chats, Carly and Markdown files
- `@` file completion shows long names in full when there's room
- The Space key on chat buttons reads “space”
- Todo titles no longer clip descenders
- Chats no longer stop drawing after a tool call with a short id such as `b1`
- Subagent cards keep streamed ACP output and show failed subagents as failed
- Esc-Esc rewind opens with the picked turn in view
- Agents finishing or waiting while Tern is minimized or hidden reach the inbox and desktop pet right away

#### Carly

- Windows no longer each use a full CPU core while a Carly task is due
- When omp can't start, Carly shows omp's own error
- Link menus in Carly's answers show all their items

#### iOS & Android

- Pinching zooms images in the image viewer and file blocks
- `tern://` links, such as pairing codes, open the app (Android)
- Gboard autocorrect replaces the word instead of appending to it (Android)
- Gboard space-bar swipes and its editing arrows move the cursor (Android)
- Keyboard Paste, Copy and Cut keys work in text fields (Android)

#### Canvas blocks

- Canvases full of handwriting zoom and lasso smoothly instead of freezing
- A mouse wheel notch no longer scrolls far too far
- A touchpad pinch no longer leaves the canvas blurry (Windows and the web client)
- Copied shapes paste as editable shapes, in the web client too
- Text boxes and their arrows grow as you type; corner-resizing scales the font, side-dragging rewraps
- Small shapes stay visible under their handles, and handles are easier to grab by finger
- Image files copied in Finder paste as the image, not its icon
- Connected arrows stay attached when nudged and no longer point backwards between overlapping shapes
- Sketch-look ellipses are smooth, and sketched shapes keep their wobble when resized
- Pictures that fail to load show a broken-image mark

#### Linux

- espanso and `xdotool type --window` type into Tern on X11
- X11: input methods such as fcitx5 recover after stalling
- Intel integrated graphics no longer drop to a few frames per second: Tern draws with OpenGL there (`WGPU_BACKEND=vulkan` for Vulkan)
- Browser blocks run on Arch's WPE WebKit 2.54+ instead of falling back to WebKitGTK
- Browser blocks: Ctrl+V pastes for real, Ctrl+Shift+V pastes plain text, and right-click opens a context menu
- WebKitGTK browser blocks open drop-down lists, and say when media can't play and which packages fix it

#### Plugins

- Plugin blocks and canvases draw with Native program surfaces off
- `provider:` brand icons in status segments match the other icons' size
- The Slow Commands example's Copy button copies the command

#### macOS

- Updates no longer hang at “Downloading · 100%” on a busy Mac, and checks no longer fail with “Invalid argument (os error 22)”
- With `tailscale = true` in `access.toml`, another VPN beside Tailscale no longer counts as Tailscale
- CJK text and Mermaid diagrams with CJK labels no longer use hundreds of MB of memory
- `tern browser` clicks land on target at non-default font sizes or pinch zoom
- Images sent through shared memory, as yazi does, show instead of failing with “Invalid argument”

#### Windows

- Agent blocks start when WSL is your shell
- WSL panes follow your current folder

#### Web client

- Large sessions load over slow links instead of timing out after 10 seconds
- On phones, scrolling a chat no longer opens the keyboard

## 0.9.7

### Added

- **CSS themes**: a `NAME.css` in the `themes` folder beside `settings.json` (Settings › Advanced shows where) joins the theme picker, can build on another theme (`@import "dark-nord";`) and updates as you edit it
- **Zoomed pane ring**: an accent rim with a light running round it marks a zoomed pane
- Park pane in the pane menu
- `tern restart` reopens every window; after a reinstall, running programs carry over to the new build (macOS and Linux)
- ⌃⌥⎋ (Ctrl+Alt+Esc on Windows and Linux) switches a screen block to View only; press it twice to send it to the screen

#### omp & agent chats

- **JSON viewer**: tool results and printed data fold into previews you click open; plugins draw it with the `json` element
- Chats fork and resume with Nushell (`nu`) as your shell

#### Windows

- **Host sessions on Windows**: Connect from mobile, `tern remote serve` and Add remote host work with a Windows PC as the host

#### iOS & Android

- CSS themes from Tern's `Themes` folder (on iOS, in the Files app beside `Plugins`)

### Changed

- Faster output with less CPU, most of all for Chinese, Japanese and Korean text and full-screen programs
- Typing, scrolling and other panes no longer lag while a program floods a pane with output
- Uses about 150 MB less memory on Apple silicon Macs while panes update
- Switching side tabs no longer moves the current session to the top

#### omp & agent chats

- `omp setup` is a native page for signing in and picking a default model; it no longer asks for symbols, composer shape or theme
- Warnings, errors and other notices read like the rest of the chat instead of terminal text

### Fixed

- Animations no longer stutter on high-refresh displays (macOS)
- Menus and popovers close when you click, scroll or pinch outside them, or click their button again
- Nerd Font icons no longer draw over the character after them
- Accents and other combining marks after a tab no longer vanish in full-screen programs
- Connecting to a host running Tern 0.3.0 or older says it's too old instead of failing with "buffer underflow"

#### omp & agent chats

- omp chats show the theme's colors again instead of white or Tern's defaults
- omp chats no longer stutter or flash uncolored lines while a diff streams in
- Images a reply links to show inline instead of as a chip with the alt text
- The "↺ rewound" tag no longer spills out of its pill (Reader chat style)

## 0.9.6

### Added

- Padding setting (Settings › Appearance › Padding) for the space around a terminal's text
- Fold long output setting (Settings › Terminal); Find opens folded output that matches

#### Plugins

- `cx:window_key()` and `TERN_WINDOW_KEY`, so `tern` commands a plugin runs reach its own window
- `agent_state` event when an agent starts, waits for input, goes idle or exits
- `budget` event when a hook pauses or resumes
- `tern plugin reload <id>` reloads one plugin

#### iOS & Android

- Scan code in Add remote host, to pair more computers

### Changed

- **Glass modals**: the palette, pickers, dialogs and omp's panels are tinted glass
- Tiles and Islands gaps and corners scale with the UI font size
- Mission Control shows each session's host
- Remote panes show "Loading from …" until their screen arrives
- Agent prompts and replies keep single line breaks
- Copied text keeps blank lines between paragraphs
- Smoother resizing in panes with long scrollback

#### Plugins

- Hooks over their time budget pause briefly instead of staying off until reload (shown in Settings › Plugins and `tern plugin list`)
- `tern inspect` shows each client's window key

### Fixed

- Agent CLIs, editors and monitors come back running after the session daemon restarts, not as plain shells
- Connecting from a phone or browser no longer resets your computer's panes, and a shared pane takes the size of the window you're using
- Sessions a closed window left on a remote host show in the next window or phone that connects
- Pasted line breaks no longer turn into "E" with Paste line breaks without Enter on
- Typing into a program's field in the transcript no longer jumps the pane to the bottom
- Scrolling back to the bottom with a mouse wheel resumes following streaming output
- Overwriting a wide (CJK) character no longer erases the next one
- Images sent through shared memory or temp files (yazi, `kitten icat`) show up, and kitty graphics are sharp on Retina
- Copying rendered Markdown keeps list markers and nesting
- The prompt's Git status no longer pins a CPU core in huge repos
- The Git view opens fast with many worktrees
- `git diff` with an external tool (difftastic) pages through less again
- zsh with fast-syntax-highlighting no longer prints "maximum nested function level reached"
- bash with ble.sh: commands and exit status are tracked again
- Tab titles set by remote shells (`user@host: ~`) show as set
- A bad value in `settings.json` no longer resets your other settings, and saving keeps unknown keys
- Font fields in Settings › Appearance no longer erase what you type
- Backspace in an empty Commands palette no longer switches to Files
- Side tabs: Rail and Studio keep their buttons inside the sidebar, + works in an auto-hidden sidebar, and menus say Move tab up/down
- Tooltips, sheets and the auto-hidden sidebar draw over browser blocks
- The Restart to update pill stays put while Tern checks for updates
- Retry on "Could not start the shell" reconnects a disconnected host
- SQLite Execute editors and notebook cells take typing again after long use
- Input-method text shows on the caret's line in notes and Markdown files
- Proxy settings reach remote sessions
- Setting up a Linux host with umask 002 works, and failed sessions say why
- `tern remote serve` names the UDP port that's in use
- Connect from mobile no longer shows codes your phone can't use after an update
- `tern wait --timeout` reports its own timeout, not a daemon error

#### omp & agent chats

- Chats no longer stop drawing after a Glob result with duplicate file names
- Agent blocks, Carly and git's AI help see what your `.zshrc` exports, such as API keys
- File links in finished replies stay clickable
- Typing in very long chats no longer lags
- The todo popover fits short panes and closes on Esc or a click outside without interrupting the agent
- An agent question's countdown ring no longer keeps the GPU busy (coil whine)
- Restored and forked agent tabs keep the native prompt off
- Keys typed into a forked or restored agent pane wait for the agent
- Composer: mode badges are no longer clipped, and the Reader style uses your UI font

#### Carly

- Carly, git's AI help and cloud hand-offs find Tern's omp without it on PATH
- Links in Carly's replies open on click; right-click opens or copies them

#### Plugins

- Window plugins see the same ids as `tern ls`, so `cx.session:pane`, `tab_of` and `layout` find blocks again
- A hook's time budget counts only the plugin's own Lua
- Tabs split over 32 levels deep keep their sessions
- Controls in a plugin block's layer (sheets, modals) take clicks
- Click actions named `open`, `toggle` or `zoom` reach the plugin when Tern has nothing to do with them
- Lists over 200 entries keep their row spacing, headings and links
- Unsupported style selectors such as `:has()` are logged by name
- Tern creates the plugins folder instead of warning on every launch

#### Web client

- No longer freezes with a Markdown or note block open
- Installed web apps connect without `?token=`
- Draws on iPad instead of a black screen
- Blocks drag by their grip to another spot or tab, with a mouse or finger
- CJK text uses your fonts when the serving machine has them

#### iOS & Android

- Chats: Enter sends on Android, Send shows on upright phones, and typed words arrive in order
- CJK text and symbols no longer show as hatched boxes on Android
- The on-screen keyboard comes back after browser blocks and app switches, and the first tap with it up works
- Tapping a field in a plugin block or omp dialog opens the keyboard; tapping a question's choice doesn't
- Holding delete keeps deleting
- Autocorrect, suggestions and dictation work in chat and Carly fields; commands and host names stay uncorrected (iPhone and iPad)
- Long-press shows Paste, Copy, Cut and Select All in fields and selects transcript text (iPhone and iPad)
- Tern reopens on your last host and session and reconnects within seconds
- Pairing says why a code was refused, and a timed-out first try still pairs
- Notices show under the top bar instead of over the composer
- The tab menu has Close block, so closing a browser page keeps the tab
- The tab menu keeps its size after pinch-zoom
- Tab lists, the theme gallery and tall sheets scroll with a finger
- Edge swipes open the side panel reliably
- Images fill the image viewer
- Carly no longer shows a dead microphone button (iPhone and iPad)
- No more idle CPU drain on Android

#### iPad

- ⌘W closes the focused browser or file block
- Trackpad and mouse wheel scroll terminals, chats and lists

#### macOS

- Tern opens on macOS 13 Ventura
- Tern opens from the Dock or Finder after sharing the screen
- Tern Remote uses the HTTPS proxy from System Settings
- Browser blocks: upload buttons open the file picker, and mouse back/forward buttons navigate
- Unhandled links (such as `tern-<plugin>://`) no longer raise an alert

#### Windows

- Agent chats in blocks no longer close right after starting
- Tern keeps rendering in CPU-drawn VMs (Hyper-V, RDP, VMware) and offers a restart if the GPU stops
- Typing no longer hitches every two seconds
- The window opens in about a second, not 10+
- Windows 10: Liquid Glass and Solid windows drag smoothly
- Typing after `ls` in an empty folder works
- Native command output no longer pushes input below the prompt
- Run as administrator opens a separate elevated window
- New tabs pick up environment variable changes without a restart
- WSL: new tabs start in the current WSL folder, and printed file paths open
- Agent chats no longer drop CJK input-method characters
- Connect from mobile, `tern remote serve` and Add remote host say hosting on Windows isn't supported yet
- Float's tab pill no longer flickers while typing
- Window buttons no longer cover New tab, pane buttons or Settings' close in Studio and Float with islands (also Linux)
- Ctrl+V in omp on a remote host pastes the local clipboard (also Linux)

#### Linux

- Tern no longer aborts at launch when WebKitGTK lacks GPU buffers (Citrix App Protection)
- Launching Tern while it runs opens a new window
- No more empty extra window beside restored ones
- Connect from mobile works without systemd (dinit, runit)
- X11: windows draw when first shown or switched to, not only once focused
- Wayland: fcitx5 and Rime survive switching windows
- Without zenity or kdialog, paste confirmations say what to install and the omp offer isn't lost
- Secrets go to GNOME Keyring or KWallet without `secret-tool`
- Browser blocks: Ctrl+C/Ctrl+V work, pasting no longer crashes on WebKitGTK 2.54.0–2.54.1, two blocks no longer fight for focus, and HiDPI pages no longer crawl

## 0.9.5

### Added

#### Browser blocks

- **Profiles**: the address bar's chip picks where a block keeps cookies and logins (shared, repository, session, a named profile or private) and clears them; Settings › General › Browser sets the default (macOS and Linux)
- Search suggestions as you type in the address field

#### omp & agent chats

- Charts can show dashed target lines; hover one to see what it marks
- Hovering the background-jobs pill shows each running job's live chart

#### Canvas blocks

- **Pencil palette**: squeeze Apple Pencil Pro for tools, colors, sizes, undo and redo at the pencil
- **Pen types**: Pen, Monoline and Fountain pen
- **Laser pointer** (K): a glowing trail that fades, for pointing things out
- **Lasso** (S): circle ink and shapes to select and move them
- A hovering Apple Pencil or tablet pen previews where it will land
- More shapes snap from hand-drawn strokes: brackets, braces, hexagons, parallelograms, stars, cylinders, pills, arcs, curves, elbow connectors and double-headed arrows; all are in the Shapes menu too
- Hold Shift while a shape snaps for perfect squares, circles and triangles, turned in 15° steps
- Snapped arrows and lines stay attached to the shapes they connect
- Scribble over handwriting to erase it
- Partial eraser (Erases › Partial) removes only the ink under it

### Changed

#### Browser blocks

- Address-field searches go to Google instead of DuckDuckGo

#### Canvas blocks

- Pen pressure draws evenly thinner or thicker, with no blobs at stroke ends
- Snapped shapes keep the width of the ink that drew them
- Lines snap even with a flick at either end

#### Windows

- The window appears sooner after launch on slower PCs

#### iOS & Android

- Split panes always show a larger drag grip on touch screens

### Fixed

- Menus too tall for the window scroll instead of running off it
- New tabs no longer show `/` without the native prompt's other segments after Tern has run a while
- Starting Tern twice at once, or right after Restart to Update, no longer opens a second Tern (Windows and Linux)

#### Browser blocks

- Plain `http://` sites and dev servers on other machines open instead of being refused as insecure (macOS)
- A block open on two devices no longer sends both back to a consent or sign-in page
- Pages that go to `about:blank` no longer jump back

#### Canvas blocks

- Shapes an outdated session daemon can't save no longer vanish silently: Tern says so once and offers Restart session daemon
- The eraser circle no longer lingers after switching tools

#### macOS

- Mail and Messages "Fill code" suggestions no longer interrupt terminals and chat composers

#### Windows

- Scoop and `starship init` in a PowerShell profile work when Tern is opened from its installer
- Ctrl+C stops programs even when Tern was started with Ctrl+C ignored (`start /b tern`)

#### iOS & Android

- Panes drag with a finger or stylus, and tabs with a stylus, instead of doing nothing
- Taps keep working after starting to drag a pane, file or table
- Styluses scroll chats, terminals, editors and lists instead of selecting text

#### iPad

- The window reaches the bottom of the screen instead of leaving a strip above the home indicator

## 0.9.4

- Smoother animations that use less power

## 0.9.3

### Added

- PTX syntax highlighting

### Changed

#### omp & agent chats

- Advisor notes show as a callout colored by severity

### Fixed

#### omp & agent chats

- Filtering omp's lists (⌃R history, models, sessions) no longer overlaps entries

#### Android

- Smoother scrolling and sidebar animation on high-refresh displays
- App icon fits the launcher and supports themed icons
- Launching no longer flashes back to the home screen
- Copy and paste work, including from the on-screen keyboard
- The back gesture opens and closes the sidebar without flickering

## 0.9.2

### Added

- Drag a pane onto + to give it its own tab, or a tab's only pane onto another tab to merge the two
- CUDA syntax highlighting

### Changed

- Notebooks: `print` shows pandas tables, figures and images as rich output

#### Tabs

- Working tabs pulse their icons in a wave instead of all at once

### Fixed

- Returning to Tern on Android no longer shows a black screen

#### omp & agent chats

- Figures, charts and text far down a long chat no longer show blank or jagged
- Images a tool showed no longer turn into "Not found" once their file is deleted
- omp's full-screen pages (such as git) fill the pane again, with no striped strip down the edge

#### Windows

- Parking a pane no longer crashes Tern

## 0.9.1

### Added

- **Inspect page**: ⌥⌘I or F12 in a browser block opens the page's Web Inspector (Edge's DevTools on Windows); on iOS, Safari on a Mac inspects it

### Changed

- Parked pane cards no longer stutter when first shown on high-resolution displays
- Mouse-wheel steps glide to a stop sooner with Settings › Terminal › Scrolling › Smooth scrolling on

#### Tabs

- Tiles and Float tabs fit their titles; crowded Tiles tabs scroll instead of shrinking

#### omp & agent chats

- Chats use less CPU while an agent works

### Fixed

- Tern no longer uses power while idle after the sign-in screen closes
- Boards keep their cards and folded sections when another program edits the file
- Changing a notebook cell's kind no longer moves it to the end of the notebook
- Trackpad scrolling and its momentum move evenly every frame instead of looking like they drop frames on high-refresh displays (macOS and Linux)

#### omp & agent chats

- Folded "Worked for …" rows no longer overlap what follows them
- `/settings` page icons no longer show a stray "…"
- SVG figures draw Chinese, Japanese, Korean and other text the built-in fonts lack instead of boxes

## 0.9.0

### Added

- **Long output folds**: output longer than two screens folds to its first and last lines once the command ends; click "▸ N more lines" or run Fold or unfold long output to expand it
- **Start folder** (Settings › General): new windows and sessions open there instead of your home folder; set New tabs start in to Start folder for tabs too
- Plugins: `-stencil-descendant-animation-delay` retimes the CSS animations of everything inside an element at once

#### omp & agent chats

- An expand button on images opens them in the lightbox

#### Tabs

- **More than terminals from +**: hold, right-click or hover + for a browser, notebook, database, board, git tab and more; drag one onto a pane to open it beside that pane

#### iOS & Android

- **Every release on mobile**: iPhone and iPad through TestFlight, Android as an APK on build.stencil.so

#### iPad

- Scribble in text fields: write with Apple Pencil, scratch out to delete, circle to select; the pencil no longer brings up the keyboard

### Changed

#### omp & agent chats

- **Faster long chats**: omp re-syncs only subtrees whose change stamp moved and places messages with a Fenwick tree (O(log n) per height change), so long chats, tool results and diffs scroll smoothly
- Screen readers read SVG figures by their description, such as what a chart plots

#### Tabs

- A working tab's icon pulses in your accent color and its title shimmers; a tab waiting on you is red instead of blue
- Tabs that don't fit scroll with a mouse wheel too, and fade at the edge hiding more
- Switching tabs is faster with long chats open

#### macOS

- Tern's threads run in QoS classes instead of the default class compilers share, so Tern stays responsive while a build keeps every core busy

#### iOS & Android

- The keyboard comes up on a tap, not after a scroll or touch and hold
- Two-finger tab swipes no longer change the text size; pinch zoom waits for a clear pinch

### Fixed

- A long `git log` or `git pull` no longer evicts earlier commands from the scrollback; its marker opens the full output in your editor
- Ctrl+C no longer types `9;5u` at the prompt after a program crashes or is killed
- `git branch`, `git status` and other command lists can be selected and copied
- ⌘T in a worktree omp created opens at the repository root
- On touchscreens, a finger scrolls Markdown and code files instead of selecting; tap places the caret, touch and hold selects a word
- Running cells right after opening a notebook on a remote host no longer loses the kernel
- `tern web serve`: Chinese, Japanese, Korean and other scripts show in the browser tab instead of boxes, in the fonts installed on the machine serving it

#### omp & agent chats

- Long chats hold still while you scroll, instead of jumping back down or drifting their scrollbar's turn markers
- An image a tool showed stays after its file is deleted or overwritten, instead of "Not found"
- ⌘↑ and ⌘↓ in the composer jump to the start or end of the message instead of scrolling the chat
- Starting a list with `-` no longer turns the line above into a heading while you type
- Long questions scroll inside split or short panes, keeping Review's Submit in view
- Files read in an eval cell show as a framed preview instead of raw text
- SVG figure text no longer goes missing when it asks for the system font or one Tern lacks
- Agent chats' queue reads "2 queued", not a bare "2"

#### Tabs

- Session icons (the 🧪 in 🧪 FLAKY) on tabs and parked cards match other icons' size and stay centered
- With many tabs, Float layout's tab pill stays inside the window and scrolls to the tab you open; Tiles layout keeps tabs readable and scrolls them instead of shrinking them to icons over +
- Clicks at the top of the window work again in Float layout with islands, Settings' close button included
- No empty strip stays at the top in Float layout with compact while the tab pill is hidden

#### Carly

- She no longer gets stuck on "Thinking…" when you ask something while she finishes other work
- Her stop button sits centered in her spinner

#### macOS

- A palm or stray finger no longer opens the tab peek during two-finger scrolls

#### Windows

- Files dragged out of Tern open in other apps and in web pages in panes

#### iPad

- Apple Pencil draws, clicks and selects again outside text fields, canvases included
- No empty strip stays at the bottom while the on-screen keyboard is hidden
- With a keyboard, editor shortcuts use ⌘ as on the Mac, and ⌃-click opens the context menu

## 0.8.4

### Added

- **Android app**: the Tern app now runs on Android phones, as on iPhone
- **iPhone layout**: swipe from the left edge for tabs, Hosts, Files and Settings; chats get a full-width composer
- **Connect from mobile**: scan the code from Connect from mobile… (palette) in the iPhone or Android app to connect, with no addresses or keys to copy
- **Start at login** (Settings › Sessions): your sessions come back when you log in, without opening a window
- omp: sessions resume after a crash, power loss or session daemon restart (needs a recent omp)
- Settings › Terminal › Scrolling › Three-finger swipes can turn off Tern's swipe gestures (macOS and Linux)
- Remote hosts: Retry in a host's menu reconnects right away

### Changed

- Touchscreens: a finger scrolls omp chats like terminals, and a flick keeps both scrolling
- After an update, an outdated session daemon restarts on its own when no running program would be lost

### Fixed

- iPhone and iPad: the screen no longer stretches while rotating, resizing or showing the keyboard
- Remote hosts: connecting over a slow link (cellular, relays) no longer gives up while a large session loads
- Windows: Ctrl+C stops the running program instead of only clearing the prompt
- Windows: `tern new tab` and `tern split` use your shell from Settings, and quoted program paths after `--` run in PowerShell
- Windows and Linux: launching Tern again brings its window forward instead of opening a second one
- Remote windows: files dragged or pasted into a pane or Carly reach the remote host instead of being refused
- omp: scrolling up while a response streams no longer snaps back down
- omp: trackpad scrolling through long chats no longer drops frames
- omp: long questions scroll instead of running off the top of the pane
- omp: the composer caret no longer blinks or uses power while Tern is in the background
- Command blocks in native view no longer look stuck: they show their latest lines and any prompt waiting on you, such as `[y/N]`
- Rendered Markdown: ⌘F (Ctrl+F on Windows and Linux) now searches the rendered text
- Carly no longer picks up what omp or other agent blocks show on screen
- Carly: the message box grows up to 8 lines instead of hiding the start of long messages
- macOS: a palm resting on the trackpad no longer turns two-finger scrolls into tab peeks or tab switches
- Graphics memory no longer grows with every tab and window
- `tern web serve` on a phone shows the phone layout and no longer zooms in when you type
- Linux: agents, omp and git installed with Nix (NixOS) are found even without your login shell's PATH
- Linux: OSC 52 copies to the primary selection no longer go missing or land on the clipboard
- Linux: the CPU renderer (Settings › Advanced › Rendering) actually renders on the CPU, or says what to install

## 0.8.3

### Added

- Added support for 3D models, PDFs, video, and audio in git diffs with automatic resolution of sibling files
- Added media viewer bar UI displaying file names, revision information, and viewer controls
- Added surface media viewer to render images, media, and 3D files in surface nodes
- Added synchronized pan and zoom across linked media viewers
- Added 'media wait' command to wait for all surface media viewers to load and settle
- Added background blob retrieval for media viewers, allowing viewing of arbitrary file revisions in Git sessions
- Added support for rendering binary STL 3D models in diffs
- Rendered Markdown: dragging a block by its handle slides the other blocks aside to show where it lands, and Esc puts everything back
- Rendered Markdown: ⌫ right after typing a Markdown shortcut (`# `, `- `, `1. `, `[ ] `, `> `, `> [!NOTE] `, ```` ``` ````, `$$`, `---`, `**bold**`) gives back the text you typed instead of the block it made
- Tab width setting now controls tab stops in code and diff regions
- **UI font size**: Settings › Appearance sets a size beside Font and beside UI font, so a small terminal font can grow without enlarging tabs, menus, blocks and settings; ⌘+ and ⌘− (Ctrl+Shift+= and Ctrl+Shift+− on PCs) still zoom both
- Added Stage::caret method to obtain pane caret position
- Settings › General › System turns Tern's integration with your system off and back on: Open in Tern and Open with in Explorer on Windows, the tern command on macOS, app menu and Open With entries on Linux; off removes them
- Command palette: omp is listed under Agents with the other agents you can open, and the agent New agent block opens shows its shortcut there
- Rendered Markdown: selecting text shows a formatting bar to turn the block into a heading, list, quote, callout or code, and to bold, italicize, strike, code or link it (⌥Tab reaches it from the keyboard)
- **Highlighting for 100+ more languages**: Zig, Dart, F#, Elm, Svelte, Vue, Less, GLSL, Fortran, Nim, Odin, Typst, Solidity, nginx, `go.mod` and more, plus LLVM IR and x86 and ARM64 assembly, in files and in Markdown code blocks

### Changed

- Upgraded image viewers to generic media viewers that support playback and interaction for advanced file types
- Updated documentation to clarify remote media handling, file size limits, and revision-based loading behavior
- Git diff media sides now include file bytes directly for improved viewer performance and reliability
- Updated answer and user tool hover footers to fade in on hover and linger half a second
- Increased copy and rewind glyph size to 24px with 24px hit boxes for better tap targets
- Adjusted spacing between user tool buttons to 10px, ensuring hit boxes just meet
- Added bottom padding to console style to provide space for hover footer line
- Updated toolbar layout in narrow mode and adjusted snapshot dimensions
- Windows: Tern adds Open in Tern to folders and itself to Open with only when you check that in the installer or turn on Settings › General › System › Explorer integration, never on its own at launch
- omp and agent chats: the line under each answer (Copy, time, tokens, cost) shows while you hover the answer, like the one under your messages, instead of always
- omp: the model pickers (/model and Switch model) show each provider's logo beside its name and its models instead of initials

### Fixed

- Rendered Markdown: the caret no longer shrinks to a sliver or disappears on an empty line, in an empty heading or after typing `#`; it is always as tall as its line, and a `#` you type shows until a space makes it a heading
- Rendered Markdown: the `/` menu no longer jumps from its last item back to its first, scrolls without moving the document, and stays inside the pane near its edges
- Pasting an image into a Markdown file saves it beside the file and shows it in place; it did nothing before
- Parked panes and pictures in picture turn see-through while you type under them in omp's composer, as they already did over a shell's cursor
- Windows: new agent and shell blocks open in the folder of the cmd shell you're in, and of shells that report their folder the way Windows Terminal reads it (nushell, oh-my-posh), instead of where Tern started
- omp: the folder in the composer bar lines up with the segments beside it in the Console and Spine chat styles, reads as one path (`/tmp`, not `/ tmp`), and keeps its last folder whole in a narrow pane
- omp: tab-indented code in diffs and code blocks no longer sprawls across the pane: a tab is three columns wide, or as many as Settings › Appearance › Tab width says
- omp and agent chats: Copy and Rewind under your messages no longer vanish as the pointer heads down to them; they stay a moment after it leaves the message, and are larger to hit
- Small text in Mermaid diagrams and SVG images no longer shows black blocks or missing letters when the drawing is shrunk to fit
- Agent chats: an image the agent reads shows the file itself, transparent and at its own size, instead of the agent's resized copy on a black square

## 0.8.2

### Added

- **Breadcrumbs for files**: a file's toolbar names its folders from its repository (else from `~`) with › between them; click one, or run Browse folder…, to look through the files beside it and open another
- Parked panes: right-click a card in the pile and drag up or down to make the pile larger or smaller; it keeps that size
- Session switcher: rename or close any session from its row with the pencil and × buttons, or with F2 and ⇧⌘⌫ (Ctrl+Shift+Backspace on Windows and Linux)
- Carly can chain agents: ask "when the left agent is done, have the right one review it, then start one to update the changelog" and she takes each step as the agent before it finishes; plugins hear the same moment with `tern.on("agent_finished")`

### Changed

- Parked panes: cards take the color of their state (idle dimmed, working slate, needing you red), with a larger badge and every card's name shown in the pile
- omp and agent chats: Copy and Rewind on your messages are icons in a quiet line under the message's bottom-left corner, shown on hover, like the line under each answer
- omp chats (Reader): the working line sits closer to the composer, and the plan's progress ends before the context window's size instead of over it
- omp's panels and dialogs (jobs, session info, usage, context, sign-in, the ask sheet, pickers and more) follow the ⌘K palette: a titled head, roomy rows, buttons in a footer that show just their label with the key in their tooltip, and short pickers sized to their rows

### Fixed

- Long lists in omp panels (over 200 rows) no longer go blank when the selection moves
- Programs running in Tern can ask for Calendar and Reminders access on macOS 14 and later instead of being refused without a prompt
- Browser blocks open local dev servers at `*.localhost` addresses (such as `http://app.localhost:3000`) instead of refusing them as insecure (macOS), and typing one no longer switches it to `https://`
- Remote hosts: pasting a screenshot or copied image into Claude Code or into omp inside tmux attaches it instead of reporting an empty clipboard; Tern saves the image on the host and pastes its path
- Carly: a watch on a block, such as "tell me when this build finishes", no longer goes off as soon as she sets it up or when Tern reopens

## 0.8.1

### Added

- **Tab resource limits**: the tab menu's vCPU and RAM sliders cap what a tab's programs use together (Experimentally launching a VM on MacOS)

### Fixed

- macOS: right-clicking a misspelled word no longer freezes Tern on some Macs
- Rendered Markdown no longer crashes when placing or extending the caret on an HTML tag beside accented text or emoji
- Rendered Markdown no longer crashes while you edit: selecting all and typing, ⏎ over a selected paragraph, the / menu, code blocks and the text around them, math and diagram source, and clicks after an HTML tag
- File editor: ⌥↓ onto an empty last line no longer crashes
- Rendered Markdown: typing in a code block no longer types the same text a second time elsewhere in the document
- omp: Esc-Esc rewind opened with the transcript scrolled back no longer shows just its bar at the top of an empty pane
- VoiceOver's increment and decrement now change the glass HUD's Opacity and Blur instead of moving between them
- Tern in the browser no longer stays blank in Safari 26
- Tern in the browser opened at a plain `http://` address other than localhost (such as from a phone) now says it needs HTTPS instead of reporting no GPU adapter

## 0.8.0

### Added

- **Tern in the browser**: `tern web serve` opens your sessions in a browser tab
- **Remote blocks**: notebooks, SQLite, git, boards and profiling work on remote hosts and in browser tabs; notebooks and git on iPhone and iPad too
- **Carly in the browser and on iOS**: tap ⌘ twice to ask her; she runs on the host's omp and can switch tabs, open files and start agents
- **omp in tmux**: omp inside tmux in a Tern pane shows its native view; tmux's status line matches Tern's pane headers (Settings › Appearance › Panes › tmux status line)
- Remote notebooks keep their kernel, and remote databases their unsaved edits, through a dropped connection or a reloaded tab
- SQLite: import and export CSV and SQL files between a remote database and this computer

### Changed

- Git: AI help in a remote repository runs omp on that host (sign in to omp there)
- Board blocks follow edits to their file as you type, keep changes other programs make, and open files in any text encoding
- Float, Tiles and Studio layouts: a tab's color label moves with the highlight when you switch tabs
- Plugins: `cx.db.open` opens databases on the focused pane's host
- Plugins: `os.time` reads date tables as local time, as standard Lua does

### Fixed

- Windows: closing and reopening Tern restores your sessions again on PCs that are slow to open the first window
- Linux: a locked keyring no longer signs you out of Stencil; Tern waits for you to unlock it
- Tabs and panes no longer disappear when all their programs end while no window is attached; they come back with fresh shells

## 0.7.3

### Added

- **Live VRML and X3D worlds**: animations, clicks, links, walk/fly/examine navigation (N), viewpoints (Page Up/Down), skies, fog and 3D text
- **Renderer setting** (Settings › Advanced › Rendering): GPU, integrated GPU or CPU (Windows, Linux); if the graphics card hangs, Tern offers to restart without it
- omp: the page omp browses follows you as a corner card in other tabs (⌃⌥⌘P hides it), and omp can work in your open browser blocks
- omp: Expand thoughts (Settings › Appearance › Programs) shows omp's thoughts in full
- Gleam syntax highlighting
- Plugins: the browser `blocks` op lists browser blocks; `release` hands a driven block back

### Changed

- Links to local HTML files open the page in a browser block instead of its source
- 3D models: VRML and X3D scenes use their own lights and the standard's default camera and sky
- 3D models: orbit, pan and zoom glide instead of jumping

### Fixed

- Typing in a new notebook no longer runs cell commands
- omp: resumed long sessions no longer show a blank transcript
- omp: Esc-Esc rewind with parked panes no longer shifts the panes up
- omp: pages it browses out of view no longer freeze or go blank
- Browser blocks: re-entering the current address no longer loads forever
- Syntax highlighting no longer colors code inside string interpolation (`{name}` in f-strings) as string
- Complex shapes and gradients no longer stall the GPU, which could freeze the screen on Intel Macs with AMD graphics

## 0.7.2

### Added

- **Desktop pet**: Desktop pet (Clawdi) in the palette puts Clawdi on your desktop, a cat that reacts to your typing and keeps track of your Claude Code and omp sessions
- Linux on ARM with musl (Alpine and others): Tern builds for it, and `tern remote setup` installs Tern on such hosts

### Changed

- "Also attached here" and the avatars in the tab bar show only people connected from other machines, no longer your own windows and scripts

### Fixed

- Files: clicking a file no longer scrolls the list somewhere else when the font size isn't the default
- Tern no longer rewrites every pane's whole scrollback and omp transcript to disk every few seconds, even with omp sitting idle; it saves only what changed

## 0.7.1

### Added

- File editor: selecting text highlights its other occurrences, with marks on the scrollbar
- File editor: ⌘L selects the line, ⌃J joins lines, and ⌘⏎ and ⌥⌘⏎ open a line below or above (Ctrl+L, Ctrl+J, Ctrl+Enter and Ctrl+Alt+Enter on PCs)
- File editor: ⌃K cuts to the end of the line and ⌃Y pastes it back; ⌘⌦ deletes to the end of the line (Ctrl+Shift+Delete on PCs)
- Plugins: `cx:pick` and `cx:prompt` ask for a choice from a list or a line of text over the focused pane

### Changed

- Carly blocks: Shift+Enter starts a new line instead of sending, and the message box grows to fit
- omp and agent chats: each shell command or eval cell is one box with its output, exit status and duration
- omp: tool output lines up with the tool's icon, and diffs (plugin `diff` too) use one line-number column
- omp: the Usage sheet shows full limit names and their reset times
- File editor: folds show their closing bracket (`{⋯}`), and the brackets around the caret are highlighted
- File editor: dragging selected text takes a brief press first; a quick drag selects instead

### Fixed

- Text in SVG images, such as omp's charts, uses the font they ask for, so labels no longer overlap or run off the edge
- QR codes drawn with block characters (`npx expo start`) no longer have gaps and scan
- Notification banners show above browser blocks and take clicks and swipes there
- Settings search keeps up with typing and shows the prompt style previews
- Search results with megabyte-long lines (`rg`, `grep`) no longer freeze Tern; lines past 4,096 bytes are cut short
- Check for Updates right after a release says an update is on its way instead of up to date, and it arrives even with Update automatically off
- File editor: folding no longer freezes or slows typing on files with unclosed or far-apart brackets
- File editor: indented blocks no longer fold short at a multi-line string or comment
- omp: double-clicking a word in the composer selects all of it, and dragging on extends by words
- Linux (Wayland): a key pressed while Tern is busy no longer types a burst of extra letters

## 0.7.0

### Added

- **Tern can manage omp**: Install omp in the palette installs the newest stable omp, keeps it up to date in the background, makes it the `omp` in every Tern terminal and links it where your shell finds it (on Windows, on your user `Path`). An omp you already have from Homebrew or mise saves most of the download and stays as it is. Settings › General › omp shows the version and any other omp that comes first on your `PATH`, and Stop managing omp removes only what Tern added. Tern offers this once per machine, unless your omp comes from a source checkout
- **ACP agent chats**: with Settings › Agents › Open agent commands as ACP chats on, typing `claude`, `codex` or `copilot` in a Tern shell opens it in Tern's own chat (`command claude` still runs its own interface); New Claude Code block in the palette, and one per installed agent, opens one in a new block
- **Settings › Agents**: pick the agent ⇧⌘A opens, choose which agents open as ACP chats, install or update Claude Code's and Codex's adapters, add your own, hand every agent your MCP servers, and let an agent use its own file and terminal tools instead of Tern's. Agent command and Agent opens moved here from Settings › General
- **Program status**: omp, agent chats and other tools that speak OSC 7501 (locally or over SSH) show on their pane's icon whether they're working, waiting on you, finished or failed, and the inbox and banners say when one needs you (with its question) or is done. Other commands show as working while they run
- **Type before the shell is ready**: what you type while a new tab's or split's shell starts shows at the prompt and reaches the shell once it's up, instead of landing above the prompt after a stray `%`; with a preset native prompt (Settings › Terminal › Prompt) the prompt shows the moment the tab opens
- **Code folding**: fold blocks in the file editor from the arrows beside the line numbers or with ⌥⌘[ and ⌥⌘] (Ctrl+Alt+[ and ] on PCs); Fold all and Unfold all are in the palette
- Agent chats show tool cards, permission sheets, model and mode pickers, plans and todos as they change, subagents with their own tool calls (`/agents` lists them), warnings and context compaction, and Cursor's questions and generated images; Settings › Agents › Show Claude's thinking adds Claude's reasoning
- Agent chats: a message sent while Claude Code or Codex works joins the running turn, `@file` mentions send the file's text along, images paste in, and folders given to `claude` or `codex` with `--add-dir` are shared
- Agent chats: `/fork`, or Fork from here on a reply, branches the chat, chats resume after Tern restarts, `/sessions` lists every folder's sessions (Tab switches, Backspace deletes), and `/log` shows every message exchanged with the agent (Export saves them)
- Agent chats: sign-in links and device codes open in a sheet, agents that sign in with an API key ask for one, the composer shows the signed-in account and rate-limit warnings, and `/logout` signs out
- File editor: drag selected text to move it (hold ⌥ as you drop to copy it, Ctrl on PCs), and ⇧⌥-click, ⇧⌥-drag or a middle-button drag selects a column
- File editor: ⌃⇧→ and ⌃⇧← grow and shrink the selection through word, string, brackets and lines (Alt+Shift on PCs); ⌃⌥← and ⌃⌥→ step through the parts of camelCase and snake_case names (Ctrl+Alt on PCs), with ⇧ to select and ⌃⌥⌫ to delete one
- Linux: text selected in the file editor becomes the primary selection, and a middle click in the editor pastes it
- Syntax highlighting gives constants, macros, attributes, fields and keys, string escapes, tags, doc comments and Markdown headings and links colors of their own
- Plugins: `content-visibility: auto` with `contain-intrinsic-size` lays out only the part of a long view near the screen, and scroll containers keep what you're reading in place when content above it changes size (`overflow-anchor: none` opts out)
- Windows: F12 opens the developer tools, as on macOS and Linux

### Changed

- **Smaller updates**: Tern downloads only what changed since your version, so updates arrive in a fraction of the time (`tern remote update` too); when a new version's patch isn't ready yet, Tern waits up to half an hour for it before downloading the whole build
- **Native text on Windows**: fonts are found by any name Windows knows them by (such as Nerd Fonts' `JetBrainsMono NFM`), fonts installed while Tern runs show up within seconds, missing characters fall back to the fonts Windows picks for your language, and text is drawn by Windows itself, following the ClearType Text Tuner
- **Every pane's state on its tab**: a split tab shows each pane's state on that pane's icon. Float and Tiles put every pane's icon before the title as a monochrome symbol of one size (emoji and Nerd Fonts icons too) in its state's color, working breathing in gray; other layouts put a dot on the icon's corner. The check and working dot at the end of the tab are gone
- Tab color labels sit at the end of the tab instead of before the title
- The Go icon (tabs, prompt, .go files) is a gopher, as easy to make out as the other program icons
- Dragging the divider between panes keeps up with the pointer instead of stuttering, most of all beside long omp transcripts
- Tern uses less power: output in one pane no longer redraws the whole window, so streaming omp replies and busy splits cost less, and shadows, blur, rounded panels and 3D models take less GPU work
- `tern` typed in a shell opens a tab in the current directory, as `tern .` does, even when Tern keeps other sessions; so does typing it in Explorer's address bar or Run on Windows
- File editor: ⌫ in leading spaces removes a whole indent, and a closing bracket typed on an empty line lines up with the line that opened it
- File editor: ⇧-click after a double- or triple-click extends by words or lines, four clicks select everything, and dragging past the left or right edge scrolls sideways
- File editor: holding ⌘ (Ctrl on PCs) underlines the link or path under the pointer, and the pointer hides while you type (on Windows, when the system is set to) and is an arrow over the line numbers

### Fixed

- omp: the working row's spinner and timer, the welcome banner and other parts no longer stay blank after a pane is parked or Tern restarts, and timers still running when you quit keep their time when Tern reopens
- omp: on older omp versions the working row no longer hugs the pane's left edge, and scrolled-back text fades out beneath it and the queued messages instead of running through them
- omp: PageUp and PageDown in the composer scroll the transcript instead of doing nothing; with a completion list open they still move through it
- omp: wide images in the transcript no longer shrink and grow while you scroll
- File editor: Page Up and Page Down move the caret a page instead of doing nothing, and on macOS Home and End go to the start and end of the line
- With Settings open, ⌘W (Ctrl+Shift+W on PCs) and ⌥⌘W close Settings instead of the block or tab you last clicked
- F1 reaches programs in the terminal and plugin blocks instead of doing nothing
- Notification banners no longer repeat an agent session's icon (such as ⏳) at the start of their title
- Native prompt: powerlevel10k's separators and prompt ends look as configured instead of turning into arrows
- Shaded color emoji (Segoe UI Emoji on Windows, color emoji fonts with gradients on Linux) draw in their colors instead of as flat brown, magenta or purple shapes
- Windows: Tern no longer lags in Parallels Desktop and on GPUs with only Direct3D 11-class features
- Windows: typing `tern` in Explorer's address bar or Run opens Tern sooner without leaving a console window up while it starts (none at all on Windows 11 24H2 and later), and the external editor set in Settings › Git no longer opens one beside it
- Windows: closing a window with Alt+F4, from the taskbar or with the system title bar's close button asks first about running programs and unsaved notebooks and databases, as Tern's own close button does
- Linux: text no longer draws as solid boxes on GeForce 600 and 700 series GPUs with the open-source NVIDIA driver

## 0.6.3

### Breaking Changes

- Plugins: `cx.canvas:open` and `cx.canvas:set` raise an error on a field they don't take, and `set` on an empty change, instead of ignoring them

### Added

- **Whiteboard layout**: Carly lines up canvas diagrams in rows, columns and grids with even gaps; plugins can open, read and edit canvas blocks the same way with `cx.whiteboard`
- Shift+Enter and Ctrl+Enter reach programs inside tmux as their own keys instead of a plain Enter when tmux's `extended-keys` is on (xterm's modifyOtherKeys)
- Plugins: a block can opt into native text editing with `features = { "edit", "undo" }` in its definition, so a click places the caret and a drag selects in its text fields

### Changed

- Rail layout: the account button shows your Stencil name beside your picture, and the bell is labeled Inbox, with its count and shortcut (⇧⌘I; Ctrl+Shift+I on PCs)
- macOS: holding a key in a terminal program, such as j in Neovim, stutters less while the Mac is busy
- Linux (Wayland): trackpad scrolling uses less CPU and keeps up better on touchpads that report faster than the display refreshes

### Fixed

- Tern no longer quits at launch on Macs that run a newer macOS through OpenCore Legacy Patcher, such as a 2015 MacBook Pro on macOS 15
- Windows PowerShell 5.1 panes open without a parse error, and Tern tracks their commands, working directory and titles again
- Pasting a screenshot or copied image into omp attaches it, and pasting copied files types their quoted paths instead of their names (in omp they attach, as when dropped)
- Windows and Linux: Shift+Insert pastes and Ctrl+Insert copies (`keybinds` in `settings.json` accept them too), and Ctrl+V in omp's composer replaces the selected text instead of pasting beside it
- Native command blocks: turning Settings › Terminal › Native command output off or on switches those already on screen, except ones you switched yourself, and long output such as `ls -l` in a big folder scrolls without jumping back and forth
- Raw command output, and other terminal output inside blocks, selects with the mouse like the terminal: drag, double-click a word, triple-click a line
- Switching back to Tern or between panes no longer scrolls a terminal you scrolled back to the bottom (Windows, and some programs elsewhere)
- Sidebar: showing or hiding it no longer freezes Tern for a second or more in busy windows, and ⌥ chords such as ⌥⌫ no longer slide a hidden sidebar out; holding ⌥ alone still does
- Parked panes: parking many panes no longer buries the screen in cards or keeps the GPU busy; the pile shows the six newest and a +N count that opens the rest
- Browser blocks: pinching over a page zooms just that page instead of all of Tern, and the block keeps its zoom after a restart
- omp: the agent hub shows running agents' time as a ticking duration (such as 8m16s) instead of a number like 496k, and the expanded todo list no longer covers the agents and jobs pills
- Carly's answers and notebook markdown: Copy on a code block copies the code again instead of only saying Copied, and clicking a Mermaid diagram opens it large
- Carly on canvases: shapes no longer land outside your view, Gemini models no longer fail with HTTP 400 "invalid JSON schema", and Cloud Code Assist and Antigravity models can attach arrows to free points and draw lines
- Mermaid sequence diagrams no longer show only their source when a participant is named like a keyword, such as `Box`, `Note` or `End User`
- The palette finds What's new: release notes when you search for "changelog"
- Plugins: `tern.d.luau` loads in luau-lsp again instead of leaving every `tern` member unknown, and block images published while the pane was hidden or before a restart show instead of "The image data has not arrived"
- `tern remote setup` no longer stops on hosts where it can't write `~/.ssh/authorized_keys`: it finds your key under another comment or options, and otherwise asks you to add it and carries on
- Windows: commands run by plugins and Carly, and installing a plugin from git, no longer open a console window or Windows Terminal tab each
- Windows: Vietnamese input methods such as UniKey and EVKey no longer drop or mix up letters (trò chuyện coming out as trò chunện)
- Windows: the native prompt shows `~` instead of the full home path in WSL and ssh shells
- macOS: with three-finger drag on, selecting text or dragging a tab no longer slides to another tab or opens the tab peek

## 0.6.2

### Added

- **Notification banners**: when an agent needs you or finishes, or a long command ends out of sight, a banner shows at the top right; click it to go there, swipe it right to dismiss it, or let it fly into the bell
- Carly parks panes and brings them back, beside your focused pane or into any tab; plugins can too, with `cx.layout:park` and `cx.layout:unpark`, and `cx.session:panes()` lists parked panes

### Changed

- Parked panes: the pile sits in the middle of the bottom edge, slides sideways when you drag a card along it, and turns see-through under the line you're typing instead of jumping to the other corner
- Parked panes: ⌃⇧↑ (Ctrl+Shift+↑ on PCs) fans the cards out large over the dimmed terminal instead of pushing it up; ↑ brings the picked card back, ↓ puts them away, and a turned card keeps its icon and code (such as 🧪 FLAKY)
- Tabs with several panes show the other panes' icons before the focused one's in the Float and Tiles layouts, and their tooltips list those panes by title instead of by program
- Programs that show images with the kitty graphics protocol, such as `kitten icat`, finish sooner and use less CPU
- Panes whose programs sit quiet use less memory (macOS and Linux)

### Fixed

- Tern no longer fails to open more than about 40 panes on macOS (`dup of fd 253 failed`)
- Parked panes: an omp pane's card shows its chat instead of an empty preview, a busy program's card no longer glows orange as if it needed you, and pointing at cards no longer blurs their titles or flips them back and forth
- Focusing a picture in picture no longer renames its tab; the tab keeps the name and icon of the pane it floats over
- omp's browser no longer takes your focus or switches tabs when a page focuses a field (macOS), and loads pages it opens while you're in another tab instead of staying blank
- Browser blocks: pages zoom with ⌘+ and ⌘− (Ctrl+Shift+= and Ctrl+Shift+− on PCs) and Settings › Appearance › Font size, and on macOS ⌘C, ⌘V, ⌘X, ⌘A, ⌘Z and Edit › Undo work in pages
- Chinese text no longer comes out blank in Mermaid diagrams and canvas PNG exports (macOS)
- Nushell as your login shell: Tern picks up its `PATH` again and finds omp; Settings › General › Shell also takes paths starting with `~/`, such as `~/.local/bin/nu`
- Linux: Tern no longer ignores every key behind Sommelier (Googlebook and ChromeOS Linux VMs) or on systems without libxkbcommon or a keyboard layout from the compositor
- Closing a tab after `reset` or another command that resets the terminal no longer asks to end a command that already finished
- Remote hosts: scanning your tailnet for Tern hosts, or declining a new or changed host key, no longer ties up one of the host's connections for seconds
- Remote windows: Tern on a Mac and a window attached to it from another Mac show the same tabs again, whichever opens first
- New Window (Ctrl+Shift+N) opens a second window on Windows instead of refusing with a session daemon error

## 0.6.1

### Breaking Changes

- Plugins: the `app-btop`, `app-bun`, `app-claude`, `app-codex`, `app-deno`, `app-helix`, `app-htop`, `app-java`, `app-ruby`, `app-rust` and `app-vim` icons are gone (the SDKs drop their names); those names now draw an empty box

### Added

- Parked panes: drag a card out of the pile onto a pane, tab or session to place it yourself, as you would a dragged pane; dropping it on a pane's center swaps the two and parks that pane
- omp: Copy on SVG, 3D and Mermaid figures copies the code they were drawn from, and clicking an SVG or Mermaid drawing opens it large to pan and zoom

### Changed

- **App icons**: programs, blocks, files and every process in the task manager show full-color, Apple-style app icons (the shell shows Tern's own); busy and waiting programs get a corner dot instead of a ring
- **Mission Control shows blocks**: each tab is laid out as its blocks pulled apart, each with its own title; click one or press ⏎ to switch to its tab with that block focused, even one hidden by zoom. Arrow keys move between blocks
- omp: a session's title icon (the 🧪 in 🧪 FLAKY: Fix flaky tests) moves onto its tile in place of omp's icon, in tabs, the palette, Mission Control and parked panes
- Parked panes: the pile grows with the window on large displays
- Programs that print a lot of text finish sooner: plain text comes in about 1.5× faster, CJK and other wide text about 1.3× faster, and accented text about 1.2× faster

## 0.6.0

### Added

- **Canvas blocks**: New canvas block (⌥⌘E; Ctrl+Alt+Shift+E on PCs) opens a whiteboard for shapes, ink, arrows, text and images that saves with the session; rough strokes snap into clean shapes, Freeform content pastes in, and it can look hand-drawn and export PNG or SVG
- **Carly on canvases**: Carly reads and draws on canvas blocks, adding, arranging, restyling and deleting what's there; ⌘Z (Ctrl+Z on PCs) undoes each of her edits in one step
- **Parked panes**: ⌃⇧↓ (Ctrl+Shift+↓ on PCs, which no longer scrolls a line) or dropping a pane on the pile at the window's bottom edge parks it with its program still running; ⌃⇧↑ (Ctrl+Shift+↑) fans parked panes out to bring one back. Each card shows the pane, and the card you pick turns over to its full title
- **Carly blocks**: New Carly block opens your conversation with Carly as a chat, earlier messages included; her answers and alerts arrive there
- **omp: run code blocks**: Run on a shell code block in omp's replies runs it in the pane's folder and shows its output below; Stop interrupts it (macOS and Linux, not on remote hosts)
- **3D models**: OBJ, PLY, VRML, X3D, STL, glTF, FBX, USD and 3DS files open as models with their textures that you turn, pan and zoom; omp's replies show models too, building up as the reply streams
- **omp: `/fork` splits the pane**: the fork opens in a new pane beside omp while the original session keeps running
- **File icons**: the Files pane and Tab completion show VS Code's Material icons for languages, tools and well-known files and folders
- **Developer tools**: ⌥⌘I or F12 (F12 on Linux) opens Chrome-style developer tools to inspect Tern's own interface, its elements and styles, and run Luau (macOS and Linux)
- omp: Source on an SVG, 3D or Mermaid figure shows the code it was drawn from; press it again for the drawing
- Settings › Keyboard › Input method turns off Japanese, Chinese, Korean and other input methods in terminals, file editors or both
- Plugins: `tern.secrets` keeps API keys and tokens in the system keychain, out of reach of other plugins and Carly, and `tern.base64` encodes and decodes base64
- Plugins: editor and input placeholders take styled text such as italics (Go SDK: `ui.Field.Placeholder` is now `ui.Rich`, so wrap a plain string in `ui.T("…")`)
- Surface protocol: programs on the same machine can hand Tern images through its blob cache (`TERN_BLOB_DIR`) instead of the terminal

### Changed

- The Tiles layout's tab bar is slimmer, giving panes a little more room
- omp: the transcript runs wider in wide panes, so diffs and search results wrap less; the composer keeps its width
- Full-screen apps, and programs that send large images or native blocks, take less CPU
- Plugins: functions exported to Carly can return up to 1 MiB instead of 16 KiB, and longer text is cut short instead of failing
- Surface protocol: a blob (`b`) no longer needs an `id`

### Fixed

- omp: a chat you scrolled up in stays on what you were reading while replies stream or the pane resizes, and SVG figures no longer vanish when you scroll back to them
- A file already open in one block opens the same way in another, from the palette, the Files pane or a split
- Programs that redraw nonstop no longer flash half-drawn screens every two seconds
- Nerd Font icons in tab titles, popups and other interface text show as icons instead of stray letters or boxes
- Tern started from a shell no longer drops frames while other programs keep the CPU busy (macOS)

## 0.5.3

### Added

- **omp: drawings in answers**: SVG figures in omp's replies show as pictures in your theme's colors, drawing in as the reply streams; right-click one to copy it as an image or as SVG
- **Attachments in Carly**: paste an image, a video or other file, or text longer than ten words into Carly's pill and it lands in your question as an attachment token (`#1`) that goes with it; ⌫ deletes a token whole

### Changed

- SVG images, icons and diagrams stay sharp throughout zooming, without waiting for a sharper image
- Add remote host and `tern remote setup` set up hosts you log in to as root: Tern's service there serves root alone, to the keys in root's `~/.ssh/authorized_keys`
- Pane headers, the status line and omp's composer show folders as omp does: projects in `/work`, `~/Projects` or `~/repos` and scratch folders in `/tmp` by name alone, git worktrees by their project

### Fixed

- Mission Control and tab peek no longer show omp chats and other tabs nearly empty: each thumbnail is the tab as you last saw it
- SVG images no longer lose their text when zoomed in the lightbox or opened in a file block
- omp: a narrow pane's composer bar no longer squeezes its chips or pushes Send past its edge: the folder, tok/s, the thinking level (folded into the model chip) and the session cost give way in turn
- Intel MacBook Pros with AMD graphics no longer freeze and restart while Tern is open: Tern draws on the Intel GPU (`STENCIL_GPU=high-performance` keeps the AMD one)

## 0.5.2

### Added

- **Faster drawing**: frames take less CPU and GPU time, so streaming omp chats, scrolling and animations stay smooth and use less power; Mission Control and tab peek reopen faster with sharper thumbnails, staging and discarding lines in Git blocks is faster in large repositories, and springy motion plays at the full 120 Hz on ProMotion displays
- **Global hotkey**: set one in Settings › Keyboard (such as ⌥Space) to bring Tern to the front from any app and hide it again (macOS and Windows)
- **Expand context in diffs**: open the unchanged lines around a change 20 at a time or all at once, as on GitHub; Z shows more around the current change, ⇧Z shows everything
- **Update remote hosts from Settings**: Settings › Hosts (or Update remote host… in the palette) offers Update on hosts running an older Tern, and your sessions there carry on; `tern remote update HOST` does the same from the command line
- **Jump to start of reply** in omp chats (⌘↑, Ctrl+Shift+Z on PCs); press again to step back reply by reply
- **Command blocks in xonsh**, as in zsh, bash, fish and PowerShell
- **File icon themes**: plugins can give every file and folder in Files its own icon, as VS Code icon packs do
- **Richer plugin images**: animated GIF, APNG and WebP, `object-fit`, crisp pixel-art scaling, and content drawn over an image
- Scroll speed setting (Settings › Terminal › Scrolling)
- Next and Previous tab across sessions in the palette, continuing into the neighboring session's tabs
- Help & documentation in the palette and the macOS Help menu
- omp: the composer bar shows the session's folder when nothing else on screen does
- omp: a Copy command button on command tool blocks
- Middle-click a block's header to close it, as on tabs
- The mouse's back and forward buttons work in browser blocks
- `tern ssh` sets up hosts the way Tern's shells do, so scripts and tmux bindings get working colors and line editing too
- `WGPU_BACKEND` (`dx12`, `vulkan`, `gl`) and `STENCIL_GPU_SPLIT=1` work around graphics drivers that draw Tern wrong

### Changed

- **Tern starts in the light appearance** unless you picked System; Settings › Appearance or Dark appearance in the palette switches back
- **Smoother mouse-wheel scrolling** that feels the same in terminals, omp chats, files, settings and lists; Smooth scrolling and Reduce Motion apply everywhere, and trackpads stay direct
- **Tab completion works like zsh's menu**: Tab puts the selected candidate in the line and Tab again moves to the next; Esc puts the line back
- Clicking a tab answers at once: its highlight sets off right away and, when showing the tab takes a moment, pauses on its way instead of the window freezing first; after any slow switch the highlight plays from its start rather than jumping
- omp: images in replies and tool output are at most 20 lines tall; click one to see it large
- ⌘K offers Open in the default browser for addresses, and a git remote's Open on the web follows Settings › General › Links
- Snap text to pixels moved to Settings › Appearance, beside the font settings
- Frames queued (Settings › Advanced › Rendering) defaults to 3 for smoother animation; a value you set before goes back to the default
- `settings.json` keeps only the settings you changed, so improved defaults reach you
- Tailscale names in `access.toml` match regardless of case
- Settings › Databases no longer has a Restore defaults button

### Fixed

- After an update, the session daemon switches to the new build as the first window attaches, with your programs still running (macOS and Linux, and `tern remote serve --user` hosts); new tabs no longer start with the old build's shell integration
- Tern Remote works behind TLS-inspecting proxies such as Zscaler by trusting the system's certificates, and an untrusted certificate error says to install the proxy's root certificate
- Tern Remote as a macOS system service admits Tailscale peers
- Remote windows: task manager blocks show and control the host's processes, New notebook creates the notebook on the host, and the Files pane lists the host's folders again after a reconnect
- Imported powerlevel10k prompts: typing right after a prompt no longer stalls, and with gitstatus off (`POWERLEVEL9K_DISABLE_GITSTATUS=true`) git shows as p10k shows it, your VCS hooks included, and a prompt too wide for the window drops right-hand segments instead of breaking
- zsh options such as `ksh_arrays`, `no_unset` or `ignore_braces` no longer break the shell integration or the native prompt
- With zsh-autosuggestions, a suggestion stays dimmed and up to date after Tab completes part of it
- PageUp and PageDown at a shell prompt page through the scrollback, as in Terminal.app
- `ls` on macOS no longer merges names one space apart into one entry
- `git log` shows each commit's full message in git's colors, and `git -p` / `--paginate` use your pager again
- Git blocks: staging lines no longer shows a sparse checkout's skipped files as deleted, discarding lines works with `core.autocrlf` (the Git for Windows default), and checkouts in folders ending in `.git` open
- JSON trees in command output (`jq`, `curl`, `cat` of a `.json` file) open and close when you click their arrows or press Enter
- omp: a turn already under way when Tern restarts or reconnects keeps its tab's working dot, and marks the tab finished when it ends
- omp: scrolling back through tool previews no longer jumps, and returning from a subagent shows the main transcript at its end
- omp: buttons in an unfocused pane work on the first click, and selecting text in an open tool block no longer folds it
- omp: code blocks holding an indented ``` fence stay whole, Edit diffs wrap long lines instead of scrolling sideways, and /model shows full model names
- omp: text no longer disappears when a Mission Control card zooms into its tab
- omp: on Linux, times follow GNOME's or Cinnamon's 12/24-hour clock
- Math in omp replies and Markdown keeps its size while you scroll
- Text no longer goes missing after zooming into a block
- Fonts: names that pick a face (`JetBrainsMono Nerd Font Mono Light`, as in kitty) work, and on macOS third-party Light weights no longer draw as ExtraLight
- Vietnamese đ draws its crossbar in the built-in Berkeley Mono
- Mermaid diagrams draw Chinese labels, and other characters the built-in fonts lack, instead of hatched boxes
- Rendering in VMware virtual machines no longer garbles text and shapes
- On macOS with Reduce transparency or Increase contrast on, your window opacity and material settings apply again
- On Windows 10, a full-screen window's blur no longer bleeds onto a neighboring monitor
- The bell and file-drop ripples fade out instead of stopping abruptly
- Ctrl+S saves a file block on Windows and Linux
- Pressing a Ctrl key that starts your own `keybinds` sequences twice sends it to the program, as tmux's prefix does
- Option as Alt's Auto choice also covers the ABC and U.S. International – PC layouts
- ⌘Q asks first while a program is busy, per Settings › Sessions › Confirm before closing
- Enter after Korean (Hangul) input sends Return instead of a line feed that omp read as Shift+Enter, and submits a field on the first press
- On Windows, the Shell setting recognizes shells however their names are capitalized
- On Linux with WebKitGTK, a page's print request no longer freezes Tern
- A wheel notch scrolls one notch on older Wayland compositors
- Plugin style sheets load the plugin's own images with `url()` instead of painting nothing

## 0.5.1

### Added

- **Tab actions in Mission Control and tab peek**: right-click a card (or press ⇧F10) to rename, close, or move the whole tab to another session on the same host, without leaving the overview. Cards now show the tab's color from the sidebar as a dot and a tinted rim
- **`tern plugin install github.com/OWNER/REPO/PATH`** installs the plugin in a folder of a GitHub repository, such as the SDK's examples: `tern plugin install github.com/stencil-hq/tern-sdk/plugins/examples/jsonx`
- **Build your own prompt** (Settings › Terminal › Prompt): start from a preset (the powerlevel10k and Starship looks, now also Catppuccin Powerline, Gruvbox Rainbow, Pastel Powerline and Tokyo Night), then change any part on its own: colors (14 palettes, each for light and dark; Tern's follows your theme), colored blocks or colored text, the blocks' shape (Rounded, Pill, Arrow, Slanted, Square, Chips or Fade, drawn as real shapes rather than font glyphs), a frame and its line ends, the gap between the sides, the prompt character (❯, ➜, λ, $… or your own), separators, how git, the directory and the clock read, icons, a blank line before each prompt, and whether past prompts collapse to their prompt character. Hovering an option previews it on every terminal and a pick applies to all of them at once; the palette cycles each part (`prompt_style`, `prompt_parts`)
- **Prompt segments**: pick what the prompt bar shows, left and right, from every segment Tern knows (languages, cloud and Kubernetes, system, environment); search them, drag or ⌥↑↓ to reorder, ⌥←→ to switch sides, and see a live preview (Settings › Terminal › Prompt, or Prompt segments… in the palette)
- **Native prompt in bash, fish and PowerShell**, not just zsh, whatever prompt their startup files set
- **`tern remote setup HOST`** sets a machine up for Tern over your own `ssh` (your `~/.ssh/config`, agent and jump hosts apply): it installs Tern there in your home if it's missing, starts Tern's service for you, lets this device in, pins the host's key and adds the host to your list, reached directly (by its name, or its Tailscale or LAN address when ssh goes through a proxy) or over iroh when UDP 8376 doesn't get through
- **Add a remote host in one click over SSH**: Add remote host (⌃⌘N) lists the hosts in your `~/.ssh/config` and sets the one you pick up for you — logs in with ssh, installs Tern there for your user, starts its service and pins its key — showing each step as it goes; a host a plain Connect could not reach or log in to offers Set up over SSH, and when ssh needs a password, Open in terminal runs the setup in a new tab where it can ask
- **Secure Keyboard Entry on macOS**: while the focused pane waits for a password (`sudo`, `ssh`, `read -s`), other apps can't read what you type, and a lock in the pane's corner says so. Tern ▸ Secure Keyboard Entry (or Toggle Secure Keyboard Entry in the palette) keeps it on whenever a Tern window is focused, as in Terminal. Settings › Keyboard › Secure Keyboard Entry has both switches and one for the lock (`auto_secure_input`, `secure_keyboard_entry`, `secure_input_indication`). On every platform, a pane waiting for a password draws its cursor as a lock
- **Tern's own traffic lights on macOS**: turn off Settings › Appearance › System traffic lights and Tern draws close, minimize and full screen in their place, as macOS does: the glyphs show while the pointer is on them, they turn gray in a background window, the close button carries the unsaved-changes dot, and ⌥-clicking the green one zooms (`system_traffic_lights`)
- **Hermes Agent, native**: Hermes's Tern frontend draws its chat natively, like omp (it speaks omp's chat vocabulary), and Tern knows it as an agent: the Agent chip, Carly can read and prompt it, its caduceus icon and gold Deck tile, and the Spine and Console chat styles sign its answers and lead its composer bar with its own mark instead of omp's

### Changed

- **omp's activity line**: the working row and the plan's todo share one line over the composer — spinner, elapsed and a hairline before the intent at the left, the todo at the right as plain text (ring · item · 2/4, a fill only under the pointer) that stays where it is when the turn ends and never takes more than half the line; the timer sits on the intent's baseline. tok/s moved into the composer bar after the effort chip, on the chips' baseline, and stays there between turns. With omp's option to fold the thinking level into the model chip, its glyph leads the chip in place of the model icon (its own tooltip and click), in every chat style
- **omp's activity line moves**: a turn's spinner pops in first, then the timer and the hairline, then the intent resolves from blur where it stands; a new intent or todo item blurs over the old one, the timer's and the todo count's changed digits roll, and the todo's ring fills with a little spring. When the turn ends the working row fades out in place while the todo stays put, and when the whole line comes or goes the transcript above glides instead of jumping. With reduced motion everything just fades or changes
- Carly knows what every setting does: she reads each one's description, choices and limits before changing it, and a value out of range is refused rather than quietly clamped
- **Carly's work folds into one line** instead of a wall of pills: while she works it names the step under way and counts them (`· 16 steps · 1 failed ›`), once she is done it sums them up above her answer, and a click unfolds them as a list, one row per step, with the commands she ran in mono
- **Remote hosts connect a round trip sooner** and send several panes' screens at once instead of trickling them in; a pane's scrollback no longer holds up its live output after a reconnect
- **Typing on remote hosts echoes at once in running programs too**: omp, vim, a REPL or ssh in a remote pane show typed characters before the round trip, as the shell prompt already did, once the program echoed the first one; keys a program does not echo and passwords never show
- **A remote link that goes quiet says so after 3 seconds** ("No answer for a few seconds; typing is kept") instead of nothing until the 10-second timeout, moves to the current network, and carries on without a resync when the host answers again; reconnecting tries at once and then at most every 2 seconds
- **Tern draws the whole prompt**, prompt character included; the shell only leaves room for it. The bar no longer disappears when you press Enter: it stays over the running command and moves to the next prompt as that one appears (a transient p10k prompt collapses to its prompt character), and the blank line before a prompt is Tern's spacing
- **Prompt segments update on the fly**: Tern works out git status, the directory, tool versions and the rest in the background (on the remote host for remote panes), so Enter never waits on them and the bar updates as they change
- Enter on an empty prompt moves the bar and the cursor to the next prompt at once, instead of after the shell's hooks have run, so holding Enter no longer leaves the bar trailing or the cursor jumping to the start of the line
- Prompts appear sooner after a command: the zsh integration no longer forks at every prompt and command
- **Restart session daemon** is always in the palette, not only when Tern can tell the daemon runs an older build (it can't tell two development builds apart), so a reinstall can be finished without quitting your programs

### Fixed

- `kitten ssh` (kitty's ssh, often aliased to `ssh` for `TERM=xterm-kitty`) no longer hangs on an empty screen: Tern hands it the data it installs on the host, and asks its questions (password, passphrase, unknown host key) right in the pane, a password unseen
- Colors work over `ssh`. Hosts didn't know Tern's terminal type (`xterm-kitty`), so `tput`, vim, htop, less, tmux and colored prompts there lost their colors or refused to start. The first time you `ssh` to a host from a Tern shell, Tern copies its terminfo entry into `~/.terminfo` there, over the same connection, so you log in once. Where it can't be copied, and in PowerShell on Windows, ssh uses `TERM=xterm-256color`
- `tern remote doctor HOST` offers this device's key, as Tern's windows do, so it tests the same login a window makes
- Remote hosts let you log in when your home or `~/.ssh` is writable by your own private group (`umask 002`, the Debian and Ubuntu default for many setups), as their sshd does; write access for other people or a shared group still keeps `authorized_keys` from counting
- A picker sheet (omp's or Hermes's model picker) that grows taller while open — a split closing, the window growing — draws rows to its new bottom instead of leaving the rest of the list blank
- The native prompt takes over from the very first prompt even when `.zshrc` sets a prompt theme (such as Debian and Ubuntu's default `prompt adam1`), which used to win until the second command, and that first prompt keeps its marks
- Clicking a row in the palette or session switcher works while a program runs in some pane. Its output re-listed the rows under the click, so a physical trackpad or mouse click usually did nothing and only a light tap got through

## 0.5.0

### Added

- **X11 on Linux**: Tern runs on Xorg as well as Wayland; `STENCIL_DISPLAY_SERVER=x11` or `=wayland` picks one
- **Swipe between tabs** with three fingers on the trackpad
- **Font settings** (Settings › Appearance): UI and Code fonts, font weight, real Bold and Italic faces, and line height (`"adjust_cell_height"`)
- **Arrow pointer** over terminals (Settings › Appearance › Cursor › Pointer)
- **File paths in omp replies** open the file at their line; ⌘-click on paths in terminal output understands `:start-end` and `#L…` and works on remote hosts
- **Git blocks on remote hosts** open that host's repository (the host needs this Tern too)
- **`tern remote doctor`** checks each layer of a remote connection and prints the fix for whatever fails; `--host` checks the host's side
- **`tern remote install --user`** sets up a per-user service without root (a systemd user unit or a launch agent)
- **Turn off sharing your sessions** (Settings › Hosts › Share sessions); connecting to other machines keeps working
- **Release notes** of every version in the palette
- `"desktop_integration": false` stops Tern writing its `tern` link and desktop entries, as Nix and Guix builds never do

### Changed

- ⌘W with no tab open closes the window; closing one of several windows ends its programs, while quitting keeps sessions
- `tern` run from a shell opens a window with its own sessions, as New Window does
- Remote hosts connect directly through router port mapping (NAT-PMP, PCP, UPnP)
- Remote panes stay responsive under heavy output
- omp's context line always shows its share and window size faintly
- The Files pane shortens long names in the middle, keeping extensions
- Side tab shortcuts show only when they fit
- While Carly thinks, her spinner becomes a stop button
- Three-finger swipes over a git block switch tabs; two-finger swipes still go back and forward

### Fixed

- Restart Tern and Restart to Update reopen your sessions, in front of your other windows
- Closing a window saves open files and settings and drops closed notes as quitting does, and no longer lingers as attached in the account menu and `tern inspect`
- Files ignore stale messages after the session daemon reconnects
- On macOS 27, Tern no longer lingers in the Dock as "Running in Background" after you quit (the session daemon is now its Login Items background item)
- On Windows, any shell (Git Bash, nu, cmd, WSL) starts as set, and files and `ls` links from a Linux host open
- omp's composer: IME text shows at the caret, ⌘Z undoes, ⌘C and ⌘X work with non-Latin input, and End reaches past chips
- omp: times follow your 12/24-hour clock, /copy's preview follows the selection, toasts stop covering the composer, and long sessions stop stalling typing
- omp: scrolling up through code previews, or a turn ending while you read back, no longer snaps the transcript toward the end
- Tab peek and Mission Control show native blocks, not blank panes
- Powerline separators fill their cells at any font size
- Shell aliases no longer break the shell integration (a zsh global alias such as `alias -g G=' | rg -i '` did)
- Aliases such as `gst` open the same native views as their commands
- Shells load your startup files again after Tern's cache is emptied
- Agent blocks follow their agent's working directory
- Git blocks open the repository you are in (tmux panes, symlinked checkouts, an exported `GIT_DIR`), skip a git that can't run, and say why when they fail
- Wrap Lines no longer freezes Tern on large files
- Elastic overscroll springs back when your fingers lift, and a trackpad swipe no longer sticks halfway
- A wheel notch scrolls Linux browser blocks a few lines, not a page
- Screen sharing on niri and other desktops without remote control falls back to view-only
- Carly no longer thinks forever when a request fails, and she and git's AI help find omp under `$XDG_DATA_HOME`
- `tern` runs in Tern's macOS terminals without a PATH link
- Check for Updates says why it can't update a Tern in Applications instead of asking to move it
- The side tab list and account popover stop naming this machine when every session runs here
- Plugin canvases receive `cx.session:event` like clicks
- Links such as `notes.md:3` in Markdown open the file at that line
- Remote logins work with ECDSA, RSA key files and P-521 keys, skip keys a host can't check, and say why when refused
- `tern remote install` no longer refuses every login silently: `--allow USER` adds a rule, and under `sudo` it offers to allow you
- Hosts reached by endpoint id work behind proxies (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`) and without pkarr, and a failed dial says which part failed
- Remote panes: holding Backspace no longer erases the prompt, `~/…` links open in the host's home, and images fail instead of loading forever when the connection drops

## 0.4.5

### Added

- **Open in Tern for folders**: right-click a folder and pick Open in Tern in Finder's Services (Quick Actions) menu on macOS, Explorer's context menu on Windows (under Show more options on Windows 11), or your file manager's Open With list on Linux. Folders dropped on Tern's Dock icon open the same way
- **Open Terminal Here on Linux**: pick Tern as your terminal in KDE's or Cinnamon's default applications, XFCE's preferred applications or `xdg-terminal-exec`, and Dolphin, Nemo and Thunar open it in the folder you right-clicked
- **Run a command in a new tab** with `tern -e COMMAND`

### Changed

- **Markdown's block menu** groups blocks under quiet section titles, with line icons and their Markdown syntax on the right
- **Markdown source toggle on PC keyboards**: Ctrl+E switches between rendered and source views on Windows, Linux and Macs with Ctrl and ⌘ swapped; ⌘E stays the key on Apple layouts. The toolbar's tooltips show your current binding, including custom rebindings
- An agent finishing its turn in the pane you're focused on no longer flashes the green ring; its glow fades. Agents finishing in other panes still get the ring

### Fixed

- **Spaces in the Markdown editor** visibly move the caret, including repeated spaces and spaces at the end of a paragraph or heading
- **Markdown Enter and deletion**: empty lines inside lists and quotes accept Enter, Backspace and Delete without losing the caret or the nested items. Splitting before spaces no longer builds hidden indentation into a code block
- **Markdown scrolling** stays put while editing tall lists. Enter above nested items or inside a long quote no longer jumps far down the document
- **Markdown blank rows** stay in source order and can each be clicked. Deleting a paragraph's last character returns to the preceding block instead of jumping toward the next heading
- **Empty Markdown callouts** take the caret when clicked; typing goes inside them, and Backspace or Delete removes the callout rather than text in a neighbouring paragraph
- Dragging a pane onto a Markdown or code editor moves the pane instead of inserting its internal drag payload into the file
- Ctrl+Shift+V pastes in file editors instead of switching Markdown to source view on PC layouts. Ghostty and kitty keymaps also copy and paste in editors with their terminal shortcuts
- omp's Esc-Esc rewind page in a long session opens at the selected turn instead of at the top of the transcript
- `tern ~/project`, Open in Tern and a file manager's folder open a tab in that folder even when Tern restores previous sessions; opening a folder at launch no longer adds a second tab at home
- ⌘C copies selected text in a browser block, and shortcuts Tern doesn't use there (⌘V, ⌘A, ⌘Z) reach the page instead of doing nothing

## 0.4.4

### Added

- **`tern` on your PATH on macOS**: when your shell can't find `tern`, Tern links it into the first of `~/.local/bin`, `~/bin`, `/usr/local/bin` and `/opt/homebrew/bin` that your shell searches and Tern can write to, so `tern remote serve` and the other commands work without typing the path inside `Tern.app`
- **Any command can draw native UI**: programs that speak the Tern Surface Protocol can now print a native block among their output instead of taking over the pane, so a CLI can ask a question with real radio buttons and checkboxes and leave its answer in your scrollback. They can also build their own elements and style them with their own CSS, which only reaches inside their block. The Tern SDK book documents the protocol, every element and its styles
- **Your cursor** (Settings › Appearance › Cursor): pick its shape (block, a softer rounded block, bar or underline), which stays put even when the shell or a program asks for another unless you let them change it, stop or smooth its blink, and let it glide to where it moves. Choose where it applies: terminals, omp's chat composer and file editors
- **Cursor trails and pulses**: effects from popular cursor shaders and Neovide, built in. A jump leaves a stretching warp, kitty's comet, a blaze, a dust of sparks or fading echoes behind; changing shape (block to bar, as Vim switches modes) sets off a ripple or a boom
- **⌘B hides or shows the sidebar** (side tabs; Ctrl+Alt+Shift+\ on Windows and Linux), also as Hide Sidebar in the palette and the View menu. A hidden sidebar still slides out when you rest the pointer on the window's left edge. In a git block ⌘B still makes a branch, and in Markdown and SQLite views it still makes text bold
- **Finished agents**: when an agent such as omp finishes its turn while it glows or out of sight, a ring of light closes around its edge, and its tab keeps a check until you look at it

### Fixed

- Tern on Windows no longer crashes when it restyles text its stylesheets draw, such as list numbers
- Carly's bar is glass from the moment it appears, instead of turning clear while it slides in and frosting over once it lands
- omp started by typing `omp` in a shell block now counts as an agent, the same as an agent block: it shows the Agent chip, Carly can find it and send it prompts, and plugins see it in `cx.agents:list()`. Agents Carly starts or prompts now glow while they work, including when she types the prompt into them herself
- Tern's icon in Finder lists and other small places on macOS shows the Tern logo instead of colored static

## 0.4.3

### Changed

- Splitting and closing panes in card layouts uses a simpler animation

### Fixed

- Tern on Windows no longer crashes on a deeply nested omp chat or Markdown file
- Long sessions no longer jump to the top or bottom while you scroll: a scrolled-up chat or scrollback keeps its place when you come back from another tab or session, and as output arrives below it
- Confluence and other Atlassian Cloud pages open in the macOS browser instead of calling it unsupported
- Resizing a window from its edge or corner on Linux keeps up with the pointer

## 0.4.2

### Added

- **Double-tap shortcuts**: tap ⌘ twice (Ctrl twice on Windows and Linux) to open Carly, in place of ⇧⌘Space. Settings › Keyboard can record a modifier double tap for any command
- **Start with voice** (Settings › Carly): Carly's microphone turns on as soon as she opens. Pressing ↵ in her empty pill also turns it on or off
- **Shader highlighting** for WGSL, HLSL and Metal files, and for code blocks in those languages in Markdown
- **Agent glow**: while a coding agent works on a task from Carly, a slowly turning ring of color glows around its block. Prompts you send yourself stay plain
- **Ripples**: a terminal bell ripples out from the cursor, and files dropped onto a terminal ripple where they land
- **`tern --version`** (or `-V`) prints the version and commit you're running

### Changed

- **Faster output**: a big `cat` or a build log streams much faster with less CPU, each pane redraws at most once per frame, and a program flooding a pane can no longer balloon Tern's memory
- **Liquid tabs**: switching tabs stretches the highlight toward the new tab like a drop of liquid, then its tail catches up (tiles, float and studio layouts)
- **Splitting and closing panes** where panes are separate cards (the tiles layout, or Islands): a new card buds out of the old one and the two pull apart; a closed card melts into the neighbor that takes its place
- **Clear glass**: the find bar, picture-in-picture chips and Carly's pill bend the text behind their edges
- **Rolling numbers**: counts roll just the digits that change, in find, completions, the inbox, git status and task-manager blocks. When a command finishes, its status line turns into the result (`✓ 412ms`)
- The Restart to update pill arrives with a wash of color as its words come into focus
- The `Thought for …` line above an omp thought is italic now, and copying a thought leaves it out

### Fixed

- omp chats no longer jump between two scroll positions while a reply with a table or long list streams in: the wheel stops fighting you, and no blank gap opens at the end
- Scrolling down an omp chat no longer kicks you back up while a task card above it updates
- Tern no longer freezes for several seconds after a program floods a pane with output
- Commands Tern runs for you see the same `PATH` as your prompt, including what `.zshrc` adds: `tern new -- COMMAND`, workspace pane commands, agent panes, notebook kernels, Carly and git's AI help. This fixes `env: bun: No such file or directory` with a bun-installed omp
- Backspace in programs that read a whole line (`read`, `cat > file`) erases all of an accented or other non-ASCII character, not just part of it
- Closing the Files pane no longer snaps the panes beside it: they grow into its space as it slides away
- Copy buttons in omp's sheets, such as `/session`, respond to clicks
- macOS traffic lights stay sharp at every font size; they blurred at non-default sizes, most visibly on non-Retina displays

## 0.4.1

### Added

- Added Snap text to pixels (Settings › Rendering): every letter lands on whole pixels, as in most terminals, so text that sits between pixels (centered labels, padding in `em`, symbols from fallback fonts) no longer blurs, at the cost of spacing up to half a pixel uneven. Plugin and theme CSS can turn it on for part of the window with `-stencil-text-snap: pixel`

### Fixed

- Fixed Tern 0.4.0 crashing at startup on Windows
- Fixed an omp chat kicking back while you read above a reply that is still streaming in: scrolling up with the mouse or trackpad now stays put as new text arrives below, instead of jolting by a line at each update

## 0.4.0

### Added

- Added Carly, a personal assistant: ⇧⌘Space (Alt+Shift+Space on Windows and Linux) or Ask Carly… in the palette opens a liquid glass pill at the window's top right that knows which block you were on. Ask, and the card under it shows her answer; ↑ and ↓ bring back earlier questions, Carly: New conversation starts over, and Esc or the × closes her (an answer that arrives while she's closed shows as a toast). She runs on your omp (the `@smol` model by default, Settings › Carly) and works Tern the way you do: she reads terminals, files, pages, git repositories, boards, databases and notebooks, types into terminals and waits for the output, opens files, links and new terminals, rearranges your tabs and splits (one Undo puts them back), changes settings, runs Tern's commands, stops processes, starts agents in new panes and hands them prompts, then waits for their replies (omp agents need a recent omp), uses your plugins and puts up canvas blocks whose buttons she answers. The microphone talks with her out loud through omp's realtime voice (needs omp signed in to ChatGPT)
- Added Carly's memory and scheduled tasks: she remembers in Markdown files you can edit (Open memory, in Settings › Carly), and keeps the reminders, recurring checks and watches you ask her for, plus a heartbeat that goes through your `HEARTBEAT.md` checklist every 30 minutes by default. Settings › Carly › Scheduled (Carly: Scheduled tasks in the palette) lists them to run, pause, edit or delete; she speaks up only when something needs you, with a notification when Tern isn't in front
- Added plugins, written in Luau: a folder with a `plugin.toml` in the plugins folder (`tern plugin dir`; on iOS, Tern's Plugins folder in the Files app) can add block types (New … block in the palette), command lenses, palette commands and key binds, replace built-in commands, open files and links its own way, and set tab and window titles, status line segments, CSS and workspaces opened at launch. `tern plugin install` (from a git URL or a folder), `list`, `reload`, `remove`, `link`, `unlink` and `types` (declarations for luau-lsp) and Settings › Plugins manage them. Installing a plugin means trusting it: plugins can read and write files, run programs and make network requests
- Added profiling a process into a flame graph: pick a process in a task-manager block and choose Profile (in its right-click menu or the block's footer, or Profile process in the palette). Tern samples it for 20 seconds (⏎ stops sooner) and opens the flame graph beside it: double-click a box to zoom in and Esc to step back out, `i` flips between top-down and bottom-up, the Functions list sorts by self or total time and lights every call of the function you pick, and a thread picker, Search (⌘F) and an Idle switch for threads parked waiting narrow it down. Names are shortened and colored by crate or library. It uses `sample` on macOS, `perf` on Linux (Tern says how to install and allow it) and its own sampler on Windows, for processes on this machine
- Added `sudo tern remote update` to bring a machine set up with `tern remote install` to the newest Tern: open the link it prints and confirm the code to sign in; connected windows reconnect at once and everyone's sessions carry on in the new version with their programs still running
- Added System title bar (Settings › Appearance) on Linux and Windows: the system's title bar and window controls above the tab bar instead of Tern's own
- Added support for the system's Reduce transparency and Increase contrast settings: the first makes the tab bar, palette, sheets, popovers and omp's composer opaque, without blur; the second strengthens text and outlines floating panels
- Added `tern capture --surfaces`, which includes the text of omp chats in text and HTML captures
- Added Kick off to cloud, an experimental preview that stays hidden unless Tern starts with `TERN_KICKOFF=1`: from the palette, it sends the focused pane's git checkout as it stands, uncommitted changes included, to a cloud.stencil.so machine and connects the window to it, so you carry on working there (Settings › Hosts › Cloud)

### Changed

- On KDE Plasma and other Linux desktops that draw their own title bars, Tern's window now has the tab bar as its title bar with Tern's own minimize, maximize and close at its end, as on GNOME and Windows
- Made buttons, tabs, menus and other controls show the arrow pointer, as native apps do; the hand now shows only over links
- Made white text and icons on filled blue, green and red buttons, badges and checks easier to read
- Made long omp chats lighter to open and switch to: images decode in the background, and long code blocks, lists and tables in a reply lay out only the part on screen

### Fixed

- Fixed clicking + sometimes jumping back to the tab you came from, or leaving the tab bar on that tab while showing the new, empty one
- Fixed clicking an item in a right-click or ⋯ menu on macOS closing the menu without running its action
- Fixed clicking into another pane sometimes leaving keys and ⌘W with the pane you came from: clicking a video, PDF or audio file or a notebook's interactive output, right-clicking an item in omp's chat, or tabbing into a block now focuses its pane
- Fixed switching to a tab with a long omp chat stalling when the pointer was over a block
- Fixed scrolling up a long omp chat snapping you back toward the end as messages came into view taller or shorter than expected: what you're reading now stays put, also when the pane is resized
- Fixed scrolling a little inside long output (an expanded tool's or command's output) carrying the pane on to the output's end or start
- Fixed omp's chat disappearing above the jobs, todos and agents pills when scrolled back: it now runs on behind them and fades out just above the composer
- Fixed omp's chat jumping into place only after the composer finished folding or unfolding as you switch panes: it now moves with the composer
- Fixed omp's "F5 to retry" hint after an interrupted tool call showing as a stray line at the pane's edge: it now takes the working row's place
- Fixed Find (⌘F) in omp chats landing on matches you couldn't see: the current match now opens the collapsed tool, card or section holding it, is highlighted and scrolls into view

## 0.3.1

### Added

- Added a Scrollback setting (Settings › Terminal › Scrolling, `scrollback_lines` in settings.json, 200,000 lines by default) for how many lines each pane keeps; a change applies to running panes at once

### Changed

- Made updating Tern keep your programs running on macOS and Linux: restarting the session daemon hands its panes to the new version in place, so omp sessions, builds and editors carry on with their screens and scrollback (the first restart after installing this update still restores panes the old way)
- Made Tern work with a session daemon from another Tern version: panes with their screens and scrollback, Files panes, screen sharing and remote sign-in keep working after an update, and Tern offers to restart the daemon instead of having to replace it
- Restyled omp's welcome as a quiet splash: the omp mark beside its wordmark and version, and a tip that fades after a few seconds (needs a recent omp; an older omp's card shows unstyled)
- Made omp's browser tool open its pages in Tern whichever versions of Tern and omp you run (needs a recent omp; an older one uses its own Chromium)
- Made Tern about 20 MB smaller on disk

### Fixed

- Fixed updating Tern sometimes opening onto blank panes instead of your sessions
- Fixed panes restored after an update or a daemon restart losing the omp transcript, the command that started it and the output of a command still running
- Fixed an omp you started yourself in a shell pane not coming back when the session daemon is restored (after a crash or a restart that can't keep programs running): the shell now runs `omp --resume` on that session, while an omp you had quit stays quit
- Fixed a Tern started from one of its own panes quitting when it replaced or restarted the session daemon, leaving no window with your sessions
- Fixed the session daemon's memory climbing by hundreds of megabytes during heavy output and staying there; Find in scrollback also uses far less memory, and Clear (⇧⌘K) and programs that clear the scrollback now free it
- Fixed resizing a pane with a long scrollback briefly using close to a gigabyte of memory, and narrowed panes keeping more lines than the Scrollback setting allows
- Fixed Tern on Windows drawing on the CPU, slow and busy, when the graphics driver has no Direct3D 12 (VMs, older GPUs): it now uses the GPU through Vulkan or OpenGL, without window translucency, and Settings › Advanced › Rendering shows which is in use
- Fixed right-click menus in the Files pane and file blocks, and ⋯ menus, showing nothing on Linux
- Fixed ⌘⌫, ⌘← and ⌘→ doing nothing in programs that use the kitty keyboard protocol (agent CLIs, other TUIs): they now delete to the line's start and move to its start and end; `"cmd+backspace": "unbind"` in `keybinds` sends the chord to the program instead
- Fixed IME composition (Korean, Japanese, Chinese) showing in a separate box over the line: the text being composed now shows underlined at the cursor, in the terminal's font
- Fixed Korean, Chinese and Japanese characters drawn narrower than their two cells with the default font, so lines ended early and the cursor sat past the text
- Fixed PowerShell on Windows drawing its prompt a row too low after omp exited, with typed text echoing on the row above
- Fixed omp's plan review not scrolling to a section picked in its Contents or reached with ↑ and ↓

## 0.3.0

### Added

- Added board blocks (New board block, ⌥⌘K): a project's TODO.md, an Obsidian Kanban board or any Markdown checklist as a kanban board or a todo list beside your terminals. `##` headings are lanes and `- [ ]` items cards, with #tags, due dates (📅 2026-10-05), subtask progress and notes; drag cards between lanes or move them with ⌥ and the arrows, Space marks one done (into the Done lane when there is one), ⏎ edits, N adds, ⌘I opens its details, / filters, V switches board and list. Every change is written to the file at once and edits from other programs (an agent ticking boxes) show up as they happen; Open board… and Open as board open any Markdown file this way
- Added screen blocks (New screen block): the display of the machine a session runs on, live in a block, this machine's or a remote host's, through Tern's own links (the session daemon there shares it; macOS, Windows, and Linux on X11 or Wayland). Pick the display, fit it to the block or show it at actual size, and with Control on the pointer, wheel, keys and typed text go to it (Tern's own shortcuts stay Tern's); ⌘C and ⌘V copy and paste there, the clipboard following both ways. On macOS, missing Screen Recording or Accessibility permission shows a card that opens the right System Settings pane; on Wayland the host confirms sharing in its desktop's dialog
- Added undo to omp's composer: ⌃Z (Ctrl+Z on Windows and Linux) undoes the last change to the draft, even one cleared by mistake, instead of suspending omp (with an omp that supports it, and Native composer editing on)
- Added full keyboard control of Settings, the way omp's settings work inside Tern: ↑↓ move a focus ring from setting to setting and keep it in view, ←→ switch pages, ⏎ or Space flips a switch, steps a choice or opens a menu, typing searches, and Esc goes back one step (out of a field, clears the search, then closes). Tab stays in the sheet instead of falling into the terminal, the page tabs, theme gallery and prompt styles are each one Tab stop with arrows inside, and ←→ on the sheet's edge resizes it. In Settings › Git, the identity profiles are one Tab stop too: ↑↓ pick one and Delete removes it
- Added Focus tab list (palette) to reach the tab bar or the vertical tab list from the keyboard: arrows move between tabs, ⏎ switches to one, Esc goes back to the terminal
- Added ← and → to switch the palette's scopes while nothing is typed, as Tab and ⇧Tab do; once you type, they move the caret again
- Added deleting branches in bulk: right-click a branch folder in the Files pane's Refs tab to delete every branch in it, only those whose upstream is gone, or to copy its prefix. Branches checked out in a worktree are left alone and named in the confirmation, and one Undo brings the whole batch back

### Changed

- Changed the palette's keys to VS Code's: ⇧⌘P lists only commands and ⌘P opens a file, and in the palette typing `>` switches to commands while ⌫ in an empty query goes back to files. Insert path moves from ⌘P to ⌥⌘P. On Windows and Linux, Ctrl+Shift+P still opens the whole palette and Ctrl+Shift+F1 lists only commands
- Changed the font size to scale the whole window, not only the panes: the tab bar and tab list, the status line, Settings, SQLite blocks, the palette and pickers, peek, toasts and tooltips now grow and shrink with the terminal text. SQLite's text sizes are sizes at the default font, and its SQL editor and results now default to 10pt like the rest of the block
- Changed git blocks' AI help (explaining commits, writing commit messages, AI staging) to run through omp on your omp sign-ins instead of a separate endpoint and API key: Settings › Git › AI assistant keeps only Model, an omp model or role, and empty uses omp's commit role, else its smol role. The endpoint and API key settings and the `TERN_AI_ENDPOINT`, `TERN_AI_API_KEY` and `TERN_AI_MODEL` variables are gone; AI help needs omp installed
- Changed New notebook to open an untitled notebook that stays in memory until you save it (Save asks where), instead of writing an Untitled file to disk
- Renamed process blocks to task-manager blocks (New task-manager block); in settings.json `keybinds`, `new_process_block` is now `new_task_manager_block`
- Changed Tern's popovers, sheets and dialogs to follow one set of focus rules: opening one puts the keys in it, Tab cycles inside it and never leaks into a terminal, Esc steps back one layer, and closing gives the keys back to what had them before (a Settings field, the find bar) instead of always to the terminal. Tab strips and choice groups (Files/Changes/Refs, the git diff modes, SQLite's tabs, the Add Remote providers) are one Tab stop with arrows; lists in the inbox, Mission Control, git file lists, notebook contents and variables, and the vertical tab list move with ↑↓, Home, End, PgUp and PgDn; buttons that appeared only on hover also show for keyboard focus
- Changed Tab to scroll the control it focuses into view, and ⌥Tab to leave a data grid (Tab moves between its cells)
- Changed command lenses to say more in less room: a cargo build run through make or just folds into one Finished line, short output stays open instead of hiding in a collapsed Steps section, error and warning counts show only when they span several groups, cargo's future-incompatibility warning shrinks to the packages and the command for its report, and `git status` and `rg` stop repeating what a heading already says. Build output lines wrap and select as text, and card bodies line up with their headings

### Fixed

- Fixed Tern crashing on a click in the margin of an empty Markdown file, or on Esc in one
- Fixed Tern on Windows lagging and taking keys and clicks late while anything animated or output streamed: with VSync on (the default since 0.2.7) a frame no longer waits for the display on the window's thread, and input waiting in the queue now goes ahead of the next frame and of background wakes
- Fixed keyboard shortcuts doing nothing on Russian and other non-Latin keyboard layouts: a shortcut written with a letter (⌘T, ⌘K, Ctrl+Shift+V) now also matches the key in that letter's place on a US keyboard, and Ctrl with a letter in the terminal sends its control code (Ctrl+С interrupts), as it does on a Latin layout
- Fixed New Window (⌘N, Ctrl+Shift+N) and reopening a window hanging for seconds and then failing with "failed to fill whole buffer" while the session daemon still ran an older Tern: Tern now says so at once and offers to restart the daemon
- Fixed a window's notes reopening empty and unsaved changes in file blocks staying hidden when the session daemon attached after the window opened (a daemon still starting at login, replacing an outdated one, or reconnecting after a loss)
- Fixed changing a setting holding up the window while settings.json was written (slowest on Windows, where a virus scanner checks every new file): the file is now written in the background, and a write that fails still shows as a toast
- Fixed Tern on Windows flashing a console window for every git command it ran in the background, a burst of them when the palette or the session switcher opened in a git checkout and whenever a git block refreshed
- Fixed Tern slowing down on slow disks (Windows under a virus scanner, network drives) by looking for the focused pane's git checkout at every redraw: it now remembers the answer, and looks again when a command finishes or Tern clones or creates a repository
- Fixed a Files pane on a git checkout that holds Tern's own folders (a dotfiles repository in your home folder) running `git status` about once a second while Tern wrote its logs and saved your sessions
- Fixed typing in a terminal leaving it scrolled up when the scroll stayed within the live screen (after `clear`, over command blocks or the prompt bar): typing, pasting or dropping paths now brings the prompt back into view, as it already did from deep in the scrollback. A file block also scrolls to the caret when an input method starts composing
- Fixed Return to split (⌃⌘P) docking a picture in picture on the far side after it was thrown or moved to another corner: it now goes back into the split it left only while it still sits where it popped out, and otherwise docks beside its pane on the side it sits
- Fixed omp's composer bouncing in twice as an agent block starts
- Fixed blocks showing text at different sizes at one font size: omp's agent blocks were drawn about 8% larger than the blocks beside them, and a notebook kept the size it opened with while its outputs and toolbar didn't scale with its text. A notebook now follows the font size until you give it its own with ⌘+ and ⌘− inside it
- Fixed git blocks showing "Fetched all remotes" every few minutes as they fetched on their own: the background fetch now stays silent unless it fails, and only a Fetch you ask for reports. Settings › Git › Git notifications loses its Fetch results switch
- Fixed clicking the grip at the top of a split pane doing nothing: it now opens the pane's menu under it, with Close pane among its items (dragging the grip still moves the pane)
- Fixed closing Settings with Esc from its search field leaving the keys on the hidden field, so the terminal ignored typing until clicked
- Fixed the find bar, the inbox, Mission Control, the glass HUD, the theme picker and the tab rename field letting Tab escape into the terminal, after which Tab could never come back
- Fixed ⌘L doing nothing in a file block (it now focuses the location field, which is also reachable with Tab), and Enter on the Files pane's More button not opening its menu
- Fixed the focus stripe on pane headers sticking out past their rounded corners when pane titles show
- Fixed the `git status` lens merging two untracked files into one path when git lists them in columns (`column.ui`)
- Fixed scrolling up or down over a wide table, code block or diagram scrolling it sideways instead of the page: vertical scrolls now pass it by, and sideways scrolls (a trackpad swipe, a tilt wheel, ⇧ with a mouse wheel) scroll it, also on Linux

## 0.2.8

### Added

- Added scrollbars you can grab: a box's scrollbar shows briefly when the pointer enters it and stays while the pointer is near its edge, and its thumb drags
- Added scrolling while selecting: dragging a selection past the edge of a code block, table or list scrolls it and keeps selecting
- Added rearranging tabs by dragging them, in the tab bar and the vertical tab list: the held tab follows the pointer, the others slide out of its way, and Esc puts it back
- Added left and right arrow SVG icons
- Added SQLite blocks, a full SQLite database browser in a block: open a database (New database…, New in-memory database, Open database… and its read-only and recent variants, or any .db/.sqlite/.sqlite3/.db3 file or .sqbpro project from Finder, the Files pane or `tern open`); browse tables with per-column filters, sorting, display and conditional formats, inline editing with undo, foreign-key jumps, find and replace and the clipboard; run SQL in tabs with completion, error squiggles and results; edit pragmas, tables, indices and records; import and export CSV, JSON and SQL; Edit Cell (text, JSON, XML, hex, images including BMP, ICO and TIFF; Insert switches every editor to overwriting) and Plot sheets; SQL Log; Write Changes ⌘S, Revert and Undo; and a Databases page in Preferences
- Added notebook blocks, Jupyter notebooks in a block without IPython: open any .ipynb (New notebook, Open notebook…, Finder, the Files pane or `tern open`) and it saves back byte for byte as Jupyter writes it; code, Markdown and raw cells with Jupyter's command and edit mode keys (⇧⏎ ⌃⏎ ⌥⏎ run, A B X C V D,D Z Y M R 1–6 J K ⇧M I,I 0,0 L O), undo for cell edits, drag to reorder, collapsible headings, tags and attachments; a Python kernel of Tern's own on any interpreter it finds (virtualenvs, conda, pyenv, uv, PATH) with magics, `!` commands, `input()`, interrupt and restart; rich outputs (pandas tables, matplotlib figures, images, SVG, LaTeX, Markdown, JSON, ANSI tracebacks, tqdm progress, interactive HTML in a web view); Tab completion, ⇧Tab help, find and replace across cells, Contents, Properties, Variables and Help sheets, export to Python, Markdown and HTML, autosave and checkpoints, and a Notebooks page in Preferences
- Added `tern db PATH`: open a database or .sqbpro project read-only with --read-only, run --sql files against it, browse a --table and import --import-csv files; plus Save database as…, ⌃1–9 for recent databases (⌃⇧ inverts read-only, as Shift does when choosing one), settings files to import and export on the Databases page, and refreshing read-only databases when their file changes
- Offloaded git repository discovery to background threads to prevent UI hangs
- Added support for asynchronous git block migration to worktree roots once discovery finishes
- Added repository-keep cache: keeps up to 4 repositories open across pane switches to eliminate repeated worker initialization and file watching
- Added logs: every Tern process (windows, the session daemon, remote and web servers) keeps a log in ~/Library/Logs/Tern (%LOCALAPPDATA%\Tern\Logs on Windows, ~/.local/state/tern/logs on Linux), with crashes and their backtraces; STENCIL_LOG sets how much it records and STENCIL_TRACE records a profile to open in ui.perfetto.dev
- Added Open logs and app state and Open app data folder (palette, and Settings › Advanced › Diagnostics): the first opens the logs folder in the Files pane with a fresh snapshot of what Tern shows beside it, the second Tern's state folder
- Added animated focus stripe handoff between panes
- Added swipe-to-travel navigation for git repositories
- Added repository-aware Branches and Commits scopes to the command palette
- Added drag-and-drop support for branches and tags in the Refs view
- Added 'New Git Block' command for opening repository views
- Added AI-powered commit message generation to the git inspector
- Added git blocks (New git block, ⌥⌘G): a repository's commit graph, a commit inspector and diffs in a block, with staging and commits in the Files pane's Changes tab, branches and tags in its Refs tab, and a Git page in Preferences

### Changed

- Changed git graph rendering to correctly display merge commit rings and adjust connector lines
- Changed the font size to scale everything in and over panes, not just terminal text: context menus, file blocks' bars and rendered Markdown, the Files pane, git blocks, task-manager blocks, browser toolbars, pane headers, find, completions and quick look. The tab bar, status line, palette and settings keep their size; SQLite blocks keep their own font settings
- Changed lightbox to close when clicking on empty space of the top bar or on the frame surrounding a fitted image
- Changed eval tool UI layout: adjusted cell margins, gutter mark positioning, and prompt styling
- Changed SQLite browse default font to system font when no custom font is set
- Changed PC keybindings for recent switches to require Ctrl+Alt+Shift
- Updated git block toolbar and pane focus to support dynamic repository resolution
- Changed Files pane Refs tab to follow the active repository only while visible
- Updated dark‑theme editor background to use var(--l2) for ::after pseudo‑element
- Changed git block to focus on pointer down, bringing it to front
- Changed worktree opening to navigate the current git block in place, preserving back history
- Changed toolbar Back button visibility to reflect navigation history and show target repository name
- Updated dark theme visuals by reducing accent glows and tinting across palette, dialogs, and composer
- Updated Material::Solid description in the style picker to mention flat chrome in dark
- Added CSS rule to hide toolbar buttons with class 'gone' in the git graph view
- Removed ambient radial background in dark mode for the shell layer
- Disabled browser overlays while git dialogs or peeks are active
- Calmed the dark appearance: the palette, dialogs and omp's composer lost their accent glow and tinted edges, and surfaces step lighter as they rise
- Made the dark appearance's floating chrome flat in every material: the palette, dialogs and omp's composer are opaque, edged by hairlines, without blur
- Replaced the orange ring and glow around omp's composer while a turn runs with a comet that sweeps the composer's context line, in light and dark
- Made themed chrome stay in the theme's background family: the palette, popovers and cards are lighter steps of the background's own hue instead of the theme's card color (dark-celestial's blue, dark-synthwave's purple), and secondary text keeps only a hint of the theme's hue and reads more clearly
- Replaced the Files pane's "Can't show this folder" card with the pane sliding away: when the folder it follows is gone or can't be read, it slides out of the way and slides back once it follows one it can show

### Fixed

- Fixed PDF parsing head offset calculation to correctly locate xref subsection header
- Fixed websocket frame handling for 16-bit payload lengths
- Fixed a file block showing an image or other binary as garbled UTF-8 text when the file was empty or missing as it opened and was written afterwards (a screenshot a tool is about to save): the block now shows the image, or hex for other binary content
- Fixed a crash when the Files pane switched folders (closing a block, focusing a note, pinning a folder) right after the pointer rested on a closed folder
- Fixed the Files pane giving up its folder while a note was focused: it now keeps the folder it showed
- Fixed a picture in picture stuttering as it grows into focus (and shrinks back, pops out or docks): the motion now starts once its reflowed content is on screen instead of jumping past the time that took, focusing a long omp chat restyles a fraction of it, and re-wrapping text at a new width no longer shapes it again
- Fixed animations dropping every other frame on macOS when the display reports a shown frame a moment late: the frame now draws as soon as a buffer comes back instead of a refresh later

## 0.2.7

### Added

- Added New Window (⌘N); each window keeps its own sessions, and windows reopen at launch
- Added moving panes into another session from the picker, the pane menu, or by dropping them on a session
- Added session locks, which refuse to close a session, its tabs or blocks
- Added a close confirmation for sessions, tabs and windows with programs running (Settings: never, running programs, always); an agent counts as running only mid-turn
- Added notes attached to a session or a block (Session note, Block note in the palette)
- Added Hide side tabs, which tucks the vertical tab list into an edge strip that slides out on hover
- Added a setting to stay in the current session when clicking another session's tab
- Added a setting for where new agents open: a split, a new tab, or in place of a lone idle shell
- Added renaming remote hosts in Settings › Hosts, without reconnecting or re-trusting the key
- Added a Reduce motion setting (System, On, Off)
- Added copying tables as TSV and formulas as TeX, from a selection or the agent pane menu (Copy table, Copy TeX)
- Added a Renderer row in Preferences › Advanced showing the GPU adapter, with a warning when rendering falls back to software
- Added kinetic touchpad scrolling on Linux: scrolls coast on after the fingers lift
- Added right-click on task-manager blocks to open the pane menu, and a filter item in their menu
- Added a focus mark on the focused pane in headerless splits
- Added Settings… to the account popover, and the session switcher chord to the palette's Sessions footer
- Added a What's new note after an update: the first launch of a new version opens the release notes since the version you ran before

### Changed

- Side tabs carry the host, account, session, + and Files buttons instead of leaving them in an empty top bar
- Lowered idle CPU and GPU use: indicators animate in steps, open pickers and dialogs pause the dimmed backdrop, rendering and hit-testing redo only what changed, and minimized windows stop drawing on Windows
- VSync (`sync_to_display`) is on by default
- Panes start from a login environment instead of inheriting the daemon's (`NO_COLOR`, `CI`, `PAGER=cat` from the launching process)
- A vertical wheel scrolls wide tables sideways
- `tern <cmd> --help` and wrong calls print only that command's usage; failing to reach a daemon says to start Tern or run inside a Tern pane
- "Also attached here" names peers by key comment instead of fingerprint
- Linux builds no longer need OpenSSL, and glibc builds run on RHEL, Oracle and Rocky Linux 8 and later
- Running spinners follow the text color instead of the accent
- Composer context-meter icons sit above the line instead of across the border
- Shell-only items no longer appear in the pane menus of non-shell blocks

### Fixed

- Fixed omp live voice recording nothing on macOS: Tern now declares the privacy uses programs in it ask for (microphone, camera, system audio, speech recognition, AppleScript, local network, contacts, calendars, location, photos and more), so macOS prompts instead of refusing silently
- Fixed ⌘V with only an image on the clipboard doing nothing; omp now attaches the image
- Fixed session switches reverting while a file block was open
- Fixed `ls` splitting names with spaces into separate entries
- Fixed panes in nested splits shrinking to slivers; every pane keeps a minimum size
- Fixed the pane's directory staying stale after `cd dir && program` until the program exited
- Fixed installed fonts not being found by family name
- Fixed the slash menu staying open after a click outside it
- Fixed the Agents and Activity lists jumping back to the selection while scrolling
- Fixed long options in omp settings menus being cut off; they now wrap
- Fixed session info and other overlay text not being selectable
- Fixed agent panes jumping scroll position while long documents settle
- Fixed long agent transcripts going blank while jumping through them from the scrollbar's marks
- Fixed the scrollbar lighting marks the jump passes over instead of the one clicked
- Fixed long recent-activity summaries in the omp Agents hub preview wrapping over the rows below; truncated text now stays on one line with an ellipsis
- Fixed inline code in wrapped omp table cells overlapping the lines around it and the row dividers

## 0.2.6

### Added

- Added Open on Mermaid diagrams in file blocks and omp transcripts, showing them in the lightbox with sharp pan and zoom
- Added Copy Image and Copy Mermaid Source to the right-click menu of rendered Mermaid diagrams
- Added Copy to the Markdown block handle menu, to right-click on a rendered block, and to the pane menu over omp transcript Markdown
- Added an Overscroll switch under Settings › Terminal › Scrolling (`overscroll` in settings.json, on by default) to turn off elastic rubber-band scrolling
- Added mouse back button support to leave omp's subagent view; side buttons are passed to programs that track the mouse
- Added support for `IdentityAgent` and `IdentityFile` from `~/.ssh/config` for remote hosts, so agents like Secretive work

### Changed

- Running indicators (tabs, spinners, tools) now share one theme-aware live color, while bell, waiting and inbox marks use the theme accent
- The Add Host dialog and Settings › Hosts now explain that pairing needs `tern remote serve` with UDP port 8376 reachable (tailnet works, SSH tunnels do not)
- `tern serve` now points users at `tern remote serve` for remote connections
- Blur is now an on/off switch on Windows
- ⌘ and Super key combos Tern does not bind are now sent to programs using the kitty keyboard protocol, so omp receives them

### Fixed

- Fixed the omp todo popover not scrolling with the mouse wheel
- Fixed hidden thinking blocks still showing a collapsed "thinking" row
- Fixed high CPU usage while moving the mouse and while processes update
- Fixed Tern crashing on Linux when an agent opened a browser block in containers or on hosts that restrict user namespaces
- Fixed `WEBKIT_DISABLE_COMPOSITING_MODE` and `WEBKIT_DISABLE_DMABUF_RENDERER` having no effect with WPE WebKit on Linux
- Fixed browser blocks going silently blank on Linux when the web process crashed; they now report the failure
- Fixed the Markdown editor's right-click menu staying open and reopening on every click
- Fixed the caret getting stuck on empty list items and quotes in the Markdown editor
- Fixed selection near nested blocks, at soft-wrapped line ends, and copied list markers landing on their own line
- Fixed the islands file tree not lining up with pane cards

## 0.2.5

### Added

- Added PowerShell shell integration (pwsh and Windows PowerShell), so the files pane follows `cd` and command marks work on Windows
- Added a `swap_ctrl_cmd` setting and a Modifier section in keyboard preferences on macOS for systems where Ctrl and ⌘ are swapped (e.g. via Karabiner), alongside the Option-as-Alt choice
- Added opening relative and home-relative file paths (e.g. `docs/a.md:12`, `~/x`) from links in surfaces, resolved against the pane's working directory, with an error toast when the file doesn't exist
- Added a crash log at `%LOCALAPPDATA%\Tern\crash.log` and error dialogs for window launches that previously failed silently on Windows

### Fixed

- Fixed kitty graphics protocol images never being drawn, leaving blank space locally and over ssh
- Fixed Return in the command palette and settings search interrupting IME composition before it committed
- Fixed material and blur settings doing nothing on Windows 10
- Fixed Alt+numpad codes typing nothing and triggering Alt+digit shortcuts on Windows
- Fixed crashes on Windows caused by other apps' copies of `dxcompiler.dll`
- Fixed file paths showing a `\\?\` prefix and mismatching on Windows
- Fixed crashes when closing a focused web page with Ctrl+Shift+W and other web view teardown issues on Windows
- Fixed offscreen web views creating GL contexts on Linux
- Fixed command lenses not applying in remote panes and in panes restored from the session daemon until reopened
- Fixed Tern opening an invisible window on every launch after being closed while minimized on Windows
- Fixed restarting after an update opening more than one window
- Fixed the tok/s readout overlapping the send/stop button in the omp chat composer
- Fixed high idle CPU usage from background threads spinning while waiting

## 0.2.4

### Added

- Added task-manager blocks (New task-manager block): a live process table with CPU, memory and GPU usage, sorting, tree view, filter, row copy and quit/force-quit with confirmation
- Added Bun, Deno, Ruby and Java icons for blocks running those runtimes
- Added Security and Pasting settings: Allow/Ask/Never for programs copying to the clipboard and for program (OSC 8) links, a Program notifications toggle, and confirmation or sanitizing of risky and large pastes
- Added `notification_filters` in settings.json to drop matching program notifications
- Added a Restart Tern command to the command palette
- Added spelling suggestions to the right-click menu for misspelled words in the composer
- Added browser blocks on Linux, using WPE WebKit or WebKitGTK
- Added Ctrl word moves, word deletes, select-all and Shift selection keys in the composer on Windows and Linux
- Added native drawing of the multiline prompt frame on the input line

### Changed

- New tabs and sessions open as tabs in the current window on Linux instead of separate windows
- Box-drawing characters draw as exact vector strokes, so borders join cleanly without gaps or overlaps
- Consecutive agent thoughts collapse into one block showing their total time
- Window decorations follow the compositor's preference on Linux
- Toasts size to their text instead of a clipped half-width row

### Fixed

- Fixed restarting to update starting more than one Tern on Windows
- Fixed programs that read pasted data (bracketed paste events) getting a clipboard permission error
- Fixed Tern hanging when clicking below the output of a collapsed tool block
- Fixed tail-clamped tool output not painting the lines it shows
- Fixed picker meters replaying their fill animation on every update
- Fixed the session daemon lingering after its socket was removed

## 0.2.3

### Added

- Added a Smooth scrolling setting (Settings → Terminal → Scrolling, on by default) that scrolls the terminal by pixels and eases mouse-wheel steps; Reduce Motion keeps whole-row scrolling
- Added a Font setting in Settings → Appearance to choose the terminal grid's font family, with fallbacks and a notice when a family isn't installed
- Added color emoji, COLR and OpenType SVG glyph rendering and system font fallback on Linux
- Added Windows file associations, registered on launch and cleaned up across updates

### Changed

- Changed the working indicator to a continuously rotating animation that is easier to see
- Changed the default shell to your login shell (from `$SHELL` or your account entry), with correct session resume for fish and PowerShell
- Changed new windows to open in the shell's current directory when launched from a terminal and in your home folder otherwise, including the first tab on Windows
- Changed labels and key chords in Settings to match your platform ("this PC" on Windows and Linux)

### Fixed

- Fixed Tern showing the wrong version number in the update view
- Fixed erased cells filling with opaque black instead of the background on Windows, e.g. with PSReadLine
- Fixed hovering a folder in the Files pane showing an invalid name error on Windows
- Fixed the command palette list jumping around when scrolling with the mouse wheel
- Fixed the theme preview in Settings → Appearance getting stuck after moving the pointer from one theme to another
- Fixed the settings sheet changing size with the view zoom and switch knobs rendering blurry
- Fixed Tern rendering incorrectly on Linux GPUs that only support OpenGL ES 3.2
- Fixed Tern hanging when the Secret Service keyring doesn't respond on Linux
- Fixed deleted saved credentials reappearing when the system keyring was temporarily unavailable

## 0.2.2

### Added

- Added shortcut presets in Settings › Keyboard with the real Ghostty, kitty, cmux and tmux defaults
- Added tmux-style prefix chords, set under Settings › Keyboard › Prefix (`keymap_prefix`)
- Added General › Links preferences to open links with a plain click or ⌘-click, and to open web links in Tern or the default browser (⌥ opens the other)
- Added link items to the pane right-click menu: open the file, open the link in Tern or the browser, and copy the link or path
- Added a hand pointer over clickable URLs in terminal cells

### Changed

- Links in terminal output and omp chat now open on a single click by default
- VSync is now off by default, and its settings key is renamed to `sync_to_display`
- Removed the New Window command and its shortcuts, including ⌃↩
- Long omp transcripts and rich content now render and scroll much faster, with off-screen content skipped and images kept cached while scrolled away

### Fixed

- Fixed typing lagging by seconds on macOS when the GPU held onto frames
- Fixed Tern freezing when a program in a pane stopped reading its input
- Fixed panes stopping to redraw when a program left a synchronized update unfinished
- Fixed wide code blocks, tables and diagrams in omp chat not scrolling horizontally
- Fixed garbled host names on macOS by showing the Sharing name instead
- Fixed the omp settings sheet clipping its controls and long labels overflowing
- Fixed sign-in failing when the system keychain is unavailable by falling back to an owner-only file

## 0.2.1

### Added

- Added a "New tabs and splits open" setting under Preferences › General to choose whether ⌘T, ⌘D and ⇧⌘D open a shell or an agent

### Changed

- Themes ported from known schemes (GitHub, Nord, Catppuccin, …) now use the scheme's real terminal background, foreground and ANSI colors instead of an accent-tinted wash

### Fixed

- Fixed the account avatar not showing your profile picture for accounts signed in before pictures were supported
- Fixed the account avatar's hover background being off-center

## 0.2.0

### Added

- Added your Stencil account's profile picture to the sign-in screen and the tab bar
- Added Go to Stencil and Sign out to the host popover while signed in
- Added a Composer setting to show omp's composer as plain text or rendered Markdown
- Added compaction points and the full context window size to the context meter in omp chats, with the percentage shown on hover

### Changed

- Pane headers now default to Never
- Screenshots now frame the window on a gradient in the theme's colours with a soft shadow instead of a plain white background
- omp's working indicator is now the animated Stencil mark
- omp's composer and its progress tint now follow the theme's accent instead of a fixed purple
- Pickers such as `/resume` are slimmer, drop their title and scope toggle, and fit narrow panes
- `tern help` is reorganized into grouped, coloured sections

### Fixed

- Fixed shell aliases and other `~/.zshenv` settings missing in zsh panes
- Fixed `clear` leaving scrollback visible and lens blocks stopping after it
- Fixed Copy from the right-click menu not copying text selected in omp's composer
- Fixed the host popover flickering and losing hover while panes below it update
- Fixed Tern failing to start on clean Windows installs missing VCRUNTIME140.dll

## 0.1.2

### Added

- Added Preferences › Panes › Pane headers (never, split, always), showing each pane's title with split, float, zoom and close buttons
- Added editing shortcuts in Preferences › Keyboard: remove a chord, record a new one, reset a row, or Restore all defaults
- Added native text selection and editing in omp's chat composer (⇧/⌥/⌘ arrows, drag, ⌘A/⌘C/⌘X), toggled by the Native composer editing setting
- Added a zoomable lightbox for chat images and attachments, with pan, fit or actual size, and gallery stepping
- Added a prompt minimap on the chat scrollbar: ticks for each prompt, named on hover, jumping to it on click
- Added faster scrollback scrolling with ⌥ held on the wheel
- Added a tab context menu, and closing tabs with a middle click
- Added attaching files by dropping them onto a chat pane
- Added an effort picker for omp's thinking level
- Added a full-page view for omp's esc-esc rewind, showing dropped turns and forks
- Added chat images surviving a window restart or pane restore

### Changed

- Removed the Classic, Edge and Strip layouts; settings using them fall back to Tiles
- The command palette lists every pane (with its tab and unseen-alert dot) instead of tabs and blocks
- Clear is now the default material, with a 56pt blur
- Unfocused panes fold omp's composer to a single caption row with the session name
- The "N lines below" pill is restyled and folds to a round arrow when idle
- Reader and Spine transcripts scroll under the composer dock and fade out there
- Console shows thinking in full while it streams, then folds it away
- omp's idle recap is drawn like a thought instead of a dim line
- Panes are named after the program running in them even when a window attaches after it started
- Shortcuts match by physical key, so ⌃⇧digits work on Turkish and ⌘digits on AZERTY layouts
- On Windows and Linux, plain Ctrl chords go to the program (Ctrl+C interrupts); Tern's shortcuts move to Ctrl+Shift, with copy/paste on Ctrl+Shift+C/V
- `tern.exe` no longer opens a console window on Windows; typing `tern` in a shell runs the new `tern.com` launcher
- Notification toasts can be clicked to act on them

### Fixed

- Fixed omp tool output expanding or collapsing at random while resizing, and cutting off lines of tools below
- Fixed Reader and Spine transcripts flickering and remounting blocks while scrolling
- Fixed the transcript lurching while resizing a tail-locked pane
- Fixed the Ask sheet's scrollbar running through its rounded corners
- Fixed context meter colours not matching their legend in omp's /context view
- Fixed `clear` letting old output scroll back above the prompt, and not clearing the pane in other windows attached to the daemon
- Fixed the PiP owner ring staying stuck on a pane after the PiP was docked or closed
- Fixed omp chat input not reaching omp on Windows
- Fixed git helper processes flashing console windows on Windows
- Fixed panes opened from a window or daemon started inside a Tern pane inheriting its lens and completion settings

## 0.1.1

### Added

- Added the first beta of Tern, a GPU-rendered terminal with tabs, windows and split panes (Split right, Split down, Move pane, Even out splits, Zoom block)
- Added persistent sessions served by a background daemon, so shells survive closing the window, with Restart shell and Close session commands
- Added the `tern` CLI to script sessions: `tern ls`, `tern new`, `tern new-tab`, `tern open`, `tern run`, `tern send`, `tern kill`
- Added remote hosts: connect to other machines (including over Tailscale) and run sessions there from the same window
- Added shell integration with prompt marks: Jump to previous/next prompt, per-command blocks, and a native prompt with native shell completion
- Added command output lenses that render known command output as rich, interactive views
- Added horizontal or vertical tabs, Peek at tabs, Mission Control, Tidy tab title and a sidebar with a Files tree
- Added built-in file viewing and editing with Markdown rendering (Toggle Markdown source), diffs with Next/Previous change, and Revert to saved
- Added picture-in-picture panes for browser pages, files and notes (Open URL in picture in picture, Open URL in split, New note)
- Added agent blocks alongside shell blocks (New agent block) with Fold tool calls
- Added Find in scrollback, Open scrollback in editor, Copy on select, clickable file paths and links, and Quick Look previews
- Added a command palette and fully remappable keybindings
- Added Settings pages for appearance, keyboard, prompt and hosts, with live Reload settings from settings.json
- Added bundled themes with a theme picker, light/dark/system appearance, Automatic contrast correction and Use program colors
- Added glass window translucency and configurable window chrome
- Added font size zoom (Increase, Decrease, Reset font size) and a Screenshot command
- Added automatic updates with Check for updates and Restart to update
- Added Stencil sign-in to unlock the beta, with Sign out of Stencil
- Added moving Tern into the Applications folder on first launch on macOS
