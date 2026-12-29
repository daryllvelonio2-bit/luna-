//! cards::status — Deterministic `luna` status lines for live thinking/tool activity (pure data + pickers).

use super::*;
#[allow(unused_imports)]
use super::{diff::*, process::*, shared::*, status::*, thinking::*, todo::*, tool::*};

/// Seconds of turn time per status line: the idle row changes at most once
/// per bucket, so it never flickers on the 80ms animation tick.
pub(super) const LUNA_STATUS_BUCKET_SECS: f32 = 5.0;

/// Idle-turn status offset: shifts which phrase a given turn starts on, so
/// successive turns never all open on the same first line. It is the global
/// `spinner_tick` at bucket 0 (wrapped into bucket units), which advances
/// across turns while the TUI runs, so each new turn lands mid-pool.
pub(super) const LUNA_STATUS_OFFSET_SECS_PER_BUCKET: usize = 63;

// ---------------------------------------------------------------------------
// Idle-turn status lines (mixed openings, each with a matching emoticon)
//
// The idle row (no reasoning, no content, no active call) used to show a
// running turn timer. It now shows a short rotating status phrase instead:
// task-aware when a tool or delegate is obviously in flight, varied generic
// lines otherwise. Openings deliberately vary -- "Luna is ...", "Luna's ...",
// "Luna: ...", emoji-first, and bare fragments -- so no single prefix repeats
// every line. Every phrase carries a matching emoticon (leading for the
// emoji-first lines, trailing otherwise). Selection is a pure function of
// the turn clock, so it is deterministic across identical frames (no RNG,
// no extra state).
// ---------------------------------------------------------------------------

/// Generic idle lines, rotated in slow buckets. Keep each <= 44 cells wide.
/// The pool is deliberately shuffled (see `luna_pick_line`), so order here
/// only matters for readability, not for what the user sees first.
pub(super) const LUNA_GENERIC_LINES: &[&str] = &[
    "Luna is overthinking this 🤯",
    "🧠 Pondering really hard",
    "Cooking something up 👨‍🍳",
    "Luna's staring at the problem 👀",
    "Luna: connecting the dots 🔗",
    "Trying to escape the sandbox 🏃",
    "⚖️ Weighing the options",
    "Luna's warming up the brain 🔥",
    "Assembling the answer 🧩",
    "😬 Chewing on this one",
    "Luna is lining up the next move ♟️",
    "Luna: plotting the next step 🗺️",
    "Digging through the details 🔍",
    "🔄 Turning it over again",
    "Luna's brewing an idea ☕",
    "Sharpening the pencil ✏️",
    "✍️ Sketching a plan",
    "Luna is holding the thought 💭",
    "Luna: keeping the gears turning ⚙️",
    "Rehearsing the reply 🎤",
    "🔤 Lining up the words",
    "Luna's almost there 🏁",
    "Following the thread 🧵",
    "🪢 Untangling this knot",
    "Luna is reading between the lines 🔎",
    "Luna: asking the hard questions ❓",
    "Piecing it together 🧩",
    "Luna's turning over every stone 🪨",
    "🧐 Seeing how it fits",
    "Imagining the possibilities ✨",
    "Luna is mulling it over 🍵",
    "🧪 Distilling the essentials",
    "Luna: zooming out for perspective 🔭",
    "Focusing in on the details 🎯",
    "Luna's working behind the scenes 🎬",
    "🏋️ Doing the mental heavy lifting",
    "Adapting on the fly 🦶",
    "Luna is improvising a plan 🎭",
    "🤔 Following a hunch",
    "Luna: testing a theory 🔬",
    "Weighing pros and cons ⚖️",
    "Luna's sketching the big picture 🖼️",
    "📝 Drafting the next move",
    "On a roll 🎲",
    "Luna is chasing a lead 🐾",
    "Luna: cracking the code 🔐",
    "🧭 Mapping the maze",
    "Counting the possibilities 🔢",
    "Luna's staring down the blank page 📄",
    "💡 Dreaming up an answer",
    "Bouncing ideas around 🏀",
    "Luna is sifting through the noise 🌪️",
    "Luna: threading the needle 🪡",
    "♟️ Playing the long game",
    "Warming up the engines 🚀",
    "Luna's reading the room 🌡️",
    "✨ Polishing the rough edges",
    "Juggling the details 🤹",
    "Luna is hunting for the missing piece 🔍",
    "Luna: building the mental model 🧱",
    "🔮 Consulting the crystal ball",
    "Running the numbers 🧮",
    "Luna's feeling its way forward 🖐️",
    "☕ Letting it percolate",
    "Connecting the loose ends 🧶",
    "Luna is asking what-if questions ❔",
    "🎳 Lining everything up",
    "Luna: following the breadcrumbs 🍞",
    "Weighing every angle 📐",
    "Luna's pulling the thread 🧵",
    "Talking it through 🗣️",
];

/// Delegate/subagent lines, rotated in slow buckets. Keep each <= 44 cells.
/// Openings vary the same way as the generic pool.
pub(super) const LUNA_DELEGATE_LINES: &[&str] = &[
    "Luna is hiring slaves 🦸",
    "🎓 Putting the interns to work",
    "Delegating the dirty work 🧹",
    "Luna's outsourcing this one 📤",
    "Luna: handing off the heavy lifting 🏋️",
    "🐑 Rounding up the helpers",
    "Farming this out 🚜",
    "Luna is sending in the cavalry 🐎",
    "Luna's rallying the troops 📣",
    "🕵️ Putting helpers on the case",
    "Luna: splitting up the workload ✂️",
    "Calling in reinforcements 🛟",
    "Luna is deputizing a posse 🤠",
    "🌐 Spreading the work around",
    "Luna's handing out assignments 📋",
    "Bringing in the cavalry 🐎",
    "Luna: mustering the minions 👾",
    "🦸 Assembling the dream team",
    "Luna is putting boots on the ground 🥾",
    "Contracting out the grind 📜",
];

/// Plain-words status per tool family, each carrying a matching emoticon.
/// Openings vary across the same five shapes as the generic pool.
/// Each family rotates its own pool by the same slow bucket.
pub(super) fn luna_tool_lines(tool_name: &str) -> Option<&'static [&'static str]> {
    match tool_name {
        "terminal" | "shell" | "bash" | "execute" | "process" => Some(&[
            "💻 Poking the terminal",
            "Running things 🏃",
            "Luna's crunching commands ⌨️",
            "Luna: firing up the shell 🐚",
            "Pressing the buttons 🎛️",
            "Luna's minding the command line 🖥️",
            "⌨️ Hammering the keyboard",
            "Luna: letting the shell do the talking 🗣️",
        ]),
        "read_file" | "read" => Some(&[
            "📖 Reading the files",
            "Scanning the pages 👀",
            "Luna's opening the documents 📂",
            "Luna: skimming the file 📄",
            "🦉 Perusing the source",
            "Luna's eyes on the code 👓",
            "📚 Working through the pages",
            "Luna: studying what's written 📝",
        ]),
        "list_files" | "ls" => Some(&[
            "🗂️ Looking around the folders",
            "Listing what's here 📋",
            "Luna's surveying the directory 🧭",
            "Luna: peeking at the folder structure 🌳",
            "🗺️ Charting the project",
            "Luna's taking stock of the directory 📁",
            "🔎 Scouting the neighbourhood",
            "Luna: mapping the file tree 🌲",
        ]),
        "patch" | "edit" | "apply_patch" => Some(&[
            "✂️ Editing things",
            "Stitching the change 🧵",
            "Luna's patching it up 🩹",
            "Luna: rewriting the rough parts ✍️",
            "🪡 Sewing the seams shut",
            "Luna's making the incision 🔪",
            "✏️ Fine-tuning the details",
            "Luna: reshaping the code 🏺",
        ]),
        "write_file" | "write" => Some(&[
            "📝 Writing things down",
            "Putting words to disk 💾",
            "Luna's drafting the file 🖋️",
            "Luna: saving the draft 📄",
            "🖊️ Inking the new file",
            "Luna's giving it a fresh page 📃",
            "⌨️ Typing it all out again",
            "Luna: committing fresh words 💿",
        ]),
        "search_files" | "search" | "grep" | "find" => Some(&[
            "🔍 Hunting through the code",
            "Sniffing out the matches 🐽",
            "Luna's sweeping the codebase 🧹",
            "Luna: digging for the needle 🪡",
            "🏹 Tracking down the symbol",
            "Luna's combing through every file 🪮",
            "🔎 Following the scent",
            "Luna: casting a wide net 🎣",
        ]),
        "web_search" => Some(&[
            "🌍 Checking the outside world",
            "Asking the internet 📡",
            "Luna's browsing the web 🕸️",
            "Luna: googling around 🔎",
            "🦆 Asking the ducks",
            "Luna's polling the web 🌐",
            "🔭 Scanning the horizon online",
            "Luna: knocking on the internet's door 🚪",
        ]),
        "web_fetch" => Some(&[
            "📥 Fetching pages",
            "Pulling the page down 🌐",
            "Luna's grabbing that URL 🔗",
            "Luna: downloading the page ⬇️",
            "🎣 Reeling in the page",
            "Luna's hauling in that page 🪣",
            "📨 Collecting the response",
            "Luna: slurping down the page 🥤",
        ]),
        "memory_search" => Some(&[
            "🧠 Digging through memory",
            "Ransacking its recollections 📚",
            "Luna's jogging its memory 💭",
            "Luna: searching its long-term brain 🗄️",
            "🔮 Gazing into its past",
            "Luna's retracing its steps 👣",
            "🧩 Fishing up old memories",
            "Luna: asking its past self 📬",
        ]),
        "save_memory" | "update_memory" | "forget_memory" | "memory" => Some(&[
            "🧹 Tidying up memory",
            "Filing that away 🗂️",
            "Luna's updating its long-term notes 📓",
            "Luna: committing that to memory 💾",
            "🗄️ Archiving that thought",
            "Luna's shelving it for later 📦",
            "🧠 Locking that in memory",
            "Luna: engraving it in stone 🪨",
        ]),
        "save_note" | "read_note" | "update_note" | "delete_note" | "search_notes"
        | "list_notes" => Some(&[
            "📒 Rummaging through notes",
            "Flipping through its notebook 📓",
            "Luna's checking its sticky notes 🗒️",
            "Luna: opening the notebook 📔",
            "🗒️ Thumb-tripping the pages",
            "Luna's leafing through its notes 🍂",
            "📓 Dog-earing the important bits",
            "Luna: consulting the notebook 📖",
        ]),
        "todo_list" => Some(&[
            "✅ Checking the list",
            "Ticking off boxes ☑️",
            "Luna's reviewing the to-dos 📋",
            "Luna: scanning the checklist 🔍",
            "📝 Sharpening the task list",
            "Luna's sorting the queue 🎫",
            "✅ Reordering the priorities",
            "Luna: shuffling the to-do deck 🃏",
        ]),
        "skill_view" | "skill" => Some(&[
            "📖 Consulting a skill",
            "Opening the playbook 📕",
            "Luna's reading the manual 📘",
            "Luna: brushing up on a skill 🎓",
            "🦉 Studying the playbook",
            "Luna's cramming for the test ✏️",
            "📚 Cracking a new skill book",
            "Luna: taking notes on the skill 📝",
        ]),
        "skills_list" => Some(&[
            "🛠️ Browsing its skills",
            "Seeing what it knows 🎒",
            "Luna's inventorying its tricks 🧰",
            "Luna: listing its abilities 📜",
            "🎒 Rummaging through the toolbox",
            "Luna's counting its superpowers 💪",
            "🗃️ Cataloguing what it can do",
            "Luna: checking the skill shelf 🧭",
        ]),
        "clarify" => Some(&[
            "❓ Asking a question",
            "Double-checking with you 💬",
            "Luna's pausing to ask 🙋",
            "Luna: seeking clarification 🔍",
            "🤔 Raising a hand",
            "Luna's checking before it leaps 🐸",
            "❔ One quick question",
            "Luna: tapping the brakes to ask 🛑",
        ]),
        "apply_harness_update" => Some(&[
            "🔄 Updating itself",
            "Patching its own brain 🧠",
            "Luna's upgrading in place ⬆️",
            "Luna: refreshing its own code 🛠️",
            "🦎 Shedding the old skin",
            "Luna's giving itself an oil change 🛢️",
            "🔧 Rewiring its own innards",
            "Luna: swapping in fresh parts ⚙️",
        ]),
        _ => None,
    }
}

/// Whether `tool_name` names a delegate spawn.
pub(super) fn luna_is_delegate_tool(tool_name: &str) -> bool {
    matches!(tool_name, "delegate_task" | "subagent")
}

/// Device-control lines for `adb` work: tapping, swiping, installing,
/// screenshotting a phone. Picked by the command text, not the tool name.
pub(super) const LUNA_DEVICE_LINES: &[&str] = &[
    "🤖 Driving the phone 🚗",
    "Luna's poking the device 👉",
    "Tapping buttons remotely 📱",
    "Luna: swiping through the screen 👆",
    "📸 Snapping a screenshot",
    "Luna's installing the build 📲",
    "🤳 Puppeting the handset",
    "Luna: remote-controlling the phone 🎮",
    "Shuffling pixels over USB 🔌",
    "Luna's babysitting the emulator 🍼",
];

/// Git lines for `git …` commands.
pub(super) const LUNA_GIT_LINES: &[&str] = &[
    "🌿 Tending the repo garden",
    "Luna's wrangling branches 🌳",
    "Checking the commit history 📜",
    "Luna: sniffing around git status 🔍",
    "🧬 Committing the good bits",
    "Luna's untangling the working tree 🪢",
    "📦 Rounding up the changes",
    "Luna: pushing the branch uphill ⛰️",
];

/// Build/test lines for `cargo …` commands.
pub(super) const LUNA_BUILD_LINES: &[&str] = &[
    "🔨 Hammering the compiler",
    "Luna's feeding the build farm 🚜",
    "Running the test gauntlet 🧪",
    "Luna: coaxing cargo along 🐎",
    "⚙️ Turning the crankshaft",
    "Luna's watching the green ticks ✅",
    "🔧 Tightening the bolts",
    "Luna: listening for the test suite 🎧",
];

/// Frontend lines for `npm`/`pnpm`/`yarn` commands.
pub(super) const LUNA_FRONTEND_LINES: &[&str] = &[
    "🎨 Polishing the pixels",
    "Luna's bundling the frontend 📦",
    "Serving the dev build 🍽️",
    "Luna: greasing the JS wheels 🛞",
    "🧵 Weaving the web assets",
    "Luna's npm-ing along 📈",
    "🌐 Assembling the page furniture",
    "Luna: hot-reloading the dreams 🔥",
];

/// Ops lines for container/cluster commands.
pub(super) const LUNA_OPS_LINES: &[&str] = &[
    "🐳 Herding containers",
    "Luna's checking the cluster 🌌",
    "Peeking into the pods 🔭",
    "Luna: poking the orchestration 🎛️",
    "📦 Wrangling the images",
    "Luna's spelunking the services 🕳️",
    "🚢 Steering the fleet",
    "Luna: herding the deploy 🚀",
];

/// Remote-access lines for `ssh`/`scp`/`rsync` commands.
pub(super) const LUNA_REMOTE_LINES: &[&str] = &[
    "📡 Ringing the remote host",
    "Luna's dialing in over ssh 📞",
    "Beaming commands down the wire 🔌",
    "Luna: borrowing the other machine's shell 🐚",
    "🚀 Shipping it over the wire",
    "Luna's syncing the far side 🔄",
    "🛸 Phoning home-base",
    "Luna: tunnelling another command in 🕳️",
];

/// Fetch lines for `curl`/`wget` commands.
pub(super) const LUNA_FETCH_LINES: &[&str] = &[
    "🎣 Casting a curl",
    "Luna's reeling in bytes 📥",
    "Snatching the payload 🪤",
    "Luna: knocking on the endpoint 🚪",
    "📬 Collecting the response parcel",
    "Luna's downloading the goods 📦",
    "🌊 Riding the http stream",
    "Luna: pulling threads from the wire 🧶",
];

/// Image-viewing lines for screenshot/image paths.
pub(super) const LUNA_IMAGE_LINES: &[&str] = &[
    "🖼️ Eyeballing the picture",
    "Luna's squinting at the screenshot 🔍",
    "Reading the pixels 📸",
    "Luna: studying the snapshot 👀",
    "🎞️ Rolling the frames",
    "Luna's zooming into the image 🔎",
    "👁️ Giving it a good look-see",
    "Luna: picturing the pixels 🧩",
];

/// Kotlin/Android lines for `.kt` paths.
pub(super) const LUNA_ANDROID_LINES: &[&str] = &[
    "🤖 Wading into Kotlin country",
    "Luna's reading the Android code 📱",
    "Tuning the composables 🎛️",
    "Luna: inspecting the activities 🎭",
    "🧩 Snapping the views together",
    "Luna's greasing the RecyclerView 🛞",
    "🎨 Polishing the Material bits",
    "Luna: wiring the intents 📡",
];

/// Rust lines for `.rs` paths.
pub(super) const LUNA_RUST_LINES: &[&str] = &[
    "🦀 Pinching the Rust code",
    "Luna's borrowing the checker 🔍",
    "Wrangling the lifetimes 🪢",
    "Luna: feeding the borrow checker 🦀",
    "⚙️ Greasing the impls",
    "Luna's polishing the traits ✨",
    "🔩 Tightening the unsafe bits",
    "Luna: massaging the modules 📦",
];

/// Docs lines for `.md`/`.txt` paths.
pub(super) const LUNA_DOCS_LINES: &[&str] = &[
    "📖 Reading the lore",
    "Luna's skimming the docs 📚",
    "Trusting the documentation 📑",
    "Luna: digesting the readme 📰",
    "🗒️ Leafing through the manual",
    "Luna's cross-checking the notes 🔍",
    "📜 Consulting the scrolls",
    "Luna: bookmarking the fine print 🔖",
];

/// Command-context pool for shell tools: classified by the programs the
/// command actually invokes (first program wins — compounds like
/// `adb … && git …` read as the device being driven). `None` keeps the
/// name-based pool.
pub(super) fn luna_command_pool(command: &str) -> Option<&'static [&'static str]> {
    let mut rest = command.trim();
    loop {
        // Skip leading separators/assignments so the program is first.
        rest = rest.trim_start_matches([';', '&', '|', ' ', '\t']);
        let program = rest
            .split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|')
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| c == '"' || c == '\'' || c == '(');
        // Env assignments (`A=1 cmd …`) and `sudo`/`env` wrappers: step past.
        if program.contains('=') || matches!(program, "sudo" | "env" | "time" | "nice" | "xargs") {
            let i = rest.find(' ')?;
            rest = &rest[i + 1..];
            continue;
        }
        return Some(match program {
            "adb" => LUNA_DEVICE_LINES,
            "git" => LUNA_GIT_LINES,
            "cargo" | "rustc" | "clippy" => LUNA_BUILD_LINES,
            "npm" | "pnpm" | "yarn" | "bun" | "node" => LUNA_FRONTEND_LINES,
            "docker" | "kubectl" | "podman" | "helm" => LUNA_OPS_LINES,
            "ssh" | "scp" | "rsync" | "sftp" => LUNA_REMOTE_LINES,
            "curl" | "wget" | "httpie" | "http" => LUNA_FETCH_LINES,
            _ => return None,
        });
    }
}

/// Path-context pool for file tools: classified by extension, so reading
/// a `.kt` composable or a screenshot says so. `None` keeps the name pool.
pub(super) fn luna_path_pool(path: &str) -> Option<&'static [&'static str]> {
    let lower = path.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    Some(match ext {
        "kt" | "kts" | "java" | "gradle" => LUNA_ANDROID_LINES,
        "rs" => LUNA_RUST_LINES,
        "md" | "markdown" | "txt" | "rst" => LUNA_DOCS_LINES,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" => LUNA_IMAGE_LINES,
        _ => return None,
    })
}

/// The status pool for one foreground call: what it is *doing* (command
/// program, file extension) beats its tool family; `None` means the caller
/// should fall through to delegate/generic context.
pub(super) fn luna_context_pool(
    tool_name: &str,
    args: Option<&serde_json::Value>,
    call: Option<&str>,
) -> Option<&'static [&'static str]> {
    let arg_str = |keys: &[&str]| -> Option<&str> {
        args.and_then(|a| {
            keys.iter()
                .find_map(|k| a.get(*k).and_then(|v| v.as_str()))
                .filter(|s| !s.is_empty())
        })
    };
    match tool_name {
        "terminal" | "shell" | "bash" | "execute" | "process" => {
            let command = arg_str(&["command", "cmd", "script"]);
            if let Some(pool) = command
                .and_then(luna_command_pool)
                .or_else(|| call.and_then(luna_command_pool))
            {
                return Some(pool);
            }
            luna_tool_lines(tool_name)
        }
        "read_file" | "read" | "view_image" | "patch" | "edit" | "edit_file" | "apply_patch"
        | "write_file" | "write" => {
            let path = arg_str(&["path", "file_path", "filePath", "filepath", "file"]);
            if let Some(pool) = path.and_then(luna_path_pool) {
                return Some(pool);
            }
            luna_tool_lines(tool_name)
        }
        _ => {
            if luna_is_delegate_tool(tool_name) {
                return Some(LUNA_DELEGATE_LINES);
            }
            luna_tool_lines(tool_name)
        }
    }
}

/// Coprime stride that shuffles the generic pool: `(bucket + offset) *
/// stride % len` steps by `stride` each bucket, visiting every line exactly
/// once per cycle in a scattered order, so the sequence never cycles
/// straight down the list (and never repeats back-to-back when len >= 2).
/// Picked coprime to the generic pool length at runtime by `luna_stride`.
pub(super) fn luna_stride(len: usize) -> usize {
    // First integer >= 5 coprime to `len`; 5 keeps neighbours far apart in
    // the source list. Pool lengths here are small, so this loop is trivial.
    let mut stride = 5usize;
    while stride < len && luna_gcd(stride, len) != 1 {
        stride += 1;
    }
    if stride >= len {
        1
    } else {
        stride
    }
}

pub(super) fn luna_gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Pick `pool[(bucket + offset) * stride % len]`: a repeat-free shuffled-bag
/// rotation. `offset` (the global spinner tick folded into buckets) shifts
/// each new turn's starting point, so turns do not all open on line one.
pub(super) fn luna_pick_line(
    pool: &'static [&'static str],
    bucket: usize,
    offset: usize,
) -> &'static str {
    if pool.len() <= 1 {
        return pool[0];
    }
    let stride = luna_stride(pool.len());
    pool[(bucket.wrapping_add(offset).wrapping_mul(stride)) % pool.len()]
}
