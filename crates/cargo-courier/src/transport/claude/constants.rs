//! The names and limits of the protocol with the Courier, the form of a native Claude request, and
//! the characters that Claude reads as a message tag.

use std::ops::RangeInclusive;
use std::time::Duration;

use crate::bounded::json_shape::ShapeLimits;
use crate::cli::arguments::OptionForm;

// command line
pub(super) const CHECK_OPTION: &str = "--check";
pub(super) const LISTEN_OPTIONS: [(&str, OptionForm); 2] = [
    (CHECK_OPTION, OptionForm::Flag),
    (SESSION_OPTION, OptionForm::Value),
];
pub(super) const OTHERWISE_OPTION: &str = "--otherwise";
pub(super) const SESSION_OPTION: &str = "--session";

// connection
/// The bytes that the wait for the close of a connection reads at most.
pub(super) const CLOSE_BYTES: usize = 1_024;
/// The longest wait for the close after a complete write. Claude closes its side when it has the
/// message, so the first receipt check usually finds a record. The slot of the delivery stays in
/// use during this wait.
pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(1);
/// The bytes of one write. A socket takes a write of this size in one step, so an error of the
/// first write proves that no byte left.
pub(super) const WRITE_BYTES: usize = 4_096;

// courier end
/// The longest part of a wait between two checks of the Courier process.
#[cfg(target_os = "macos")]
pub(super) const COURIER_CHECK_INTERVAL: Duration = Duration::from_secs(1);

// endpoint
/// The folder of the Courier endpoints in the run root. Each conversation has its own folder.
pub(super) const COURIER_FOLDER: &str = "claude";
/// The hexadecimal digits of the checksum of a conversation ID that name its folder. The system
/// limits the path of a socket, and an ID can be longer.
pub(super) const COURIER_NAME_DIGITS: usize = 16;
/// The processes between a tool call check and the Courier process, and the check itself.
pub(super) const DESCENT_STEPS: usize = 4;
pub(super) const ENDPOINT_FILE: &str = "endpoint.json";
/// The files of one `listen` process.
pub(super) const ENDPOINT_FILES: [&str; 3] = [ENDPOINT_FILE, NEW_ENDPOINT_FILE, WAKE_SOCKET];
pub(super) const ENDPOINT_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  1_024,
    depth:  1,
    values: 8,
};
/// The name of the endpoint file before its publication.
pub(super) const NEW_ENDPOINT_FILE: &str = "endpoint.json.new";
/// The bytes of one read of the standard input, which has no use of its own.
pub(super) const UNUSED_INPUT_BYTES: usize = 4_096;
pub(super) const WAKE_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  256,
    depth:  1,
    values: 4,
};
/// The bytes that the check of one wake can read, with the records of the processes. The start of
/// `listen` and its `--check` have the same limit.
pub(super) const WAKE_READ_BYTES: u64 = 65_536;
pub(super) const WAKE_SOCKET: &str = "wake.sock";
/// The time that one sender has for its wake.
pub(super) const WAKE_TIMEOUT: Duration = Duration::from_secs(2);

// envelope
/// The attributes of the envelope, in their order. Each one is optional.
pub(super) const ATTRIBUTES: [&str; 6] = [
    "from",
    "from-session",
    "hop-chain",
    "from-name",
    "from-mode",
    "from-plugin",
];
pub(super) const ENVELOPE_CLOSE: &str = "\n</cross-session-message>";
pub(super) const ENVELOPE_OPEN: &str = "<cross-session-message";
/// Claude accepts 1,048,576 UTF-16 units. Each unit uses at most three UTF-8 bytes.
pub(super) const MAX_FRAME_BYTES: usize = 3 * 1_048_576;

// held folder
/// The time before a process tries to take its folder again.
pub(super) const HOLD_RETRY: Duration = Duration::from_millis(1);
/// The time that a process tries to take its folder. Another process holds the folder only for a
/// check or for the removal of its files.
pub(super) const REMOVAL_LIMIT: Duration = Duration::from_millis(100);

// hook check
pub(super) const ADDRESS_FIELD: &str = "to";
pub(super) const ALLOW: &str = "allow";
pub(super) const DENY: &str = "deny";
/// JSON uses at most this number of bytes for one byte of the text.
const ESCAPED_BYTES: usize = 6;
/// `serde_json` stops at this depth.
const HOOK_DEPTH: usize = 128;
pub(super) const HOOK_EVENT: &str = "PreToolUse";
/// The bytes of the hook input besides the message.
const HOOK_FIELD_BYTES: usize = 32_768;
/// The largest hook input that is read.
pub(crate) const HOOK_INPUT_BYTES: usize =
    HOOK_MESSAGE_COPIES * ESCAPED_BYTES * HOOK_MESSAGE_BYTES + HOOK_FIELD_BYTES;
pub(super) const HOOK_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  HOOK_INPUT_BYTES,
    depth:  HOOK_DEPTH,
    values: usize::MAX,
};
/// More than the text that a model can write in one reply.
const HOOK_MESSAGE_BYTES: usize = 1_048_576;
/// Claude adds a second copy of the message and its first line, so there is room for three copies.
const HOOK_MESSAGE_COPIES: usize = 3;
/// The time for one decision. Claude lets a tool call run after the time limit of the hook, so
/// this time is shorter than the limit that the README gives for the hook.
pub(super) const HOOK_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MESSAGE_FIELD: &str = "message";
pub(super) const SEND_TOOL: &str = "SendMessage";

// http
pub(super) const CONFLICT: &str = "HTTP/1.1 409 Conflict";
pub(super) const CONTENT_LENGTH: &str = "Content-Length";
pub(super) const GET_REQUEST: &str = "GET /request HTTP/1.1";
pub(super) const HEAD_END: &[u8] = b"\r\n\r\n";
/// The largest message that is read, with its head.
pub(super) const MESSAGE_BYTES: usize = 65_536;
pub(super) const MESSAGE_CHUNK_BYTES: usize = 4_096;
pub(super) const NOT_FOUND: &str = "HTTP/1.1 404 Not Found";
pub(super) const OK: &str = "HTTP/1.1 200 OK";
pub(super) const POST_VERIFY: &str = "POST /verify HTTP/1.1";

// receipt
/// The bytes that a read of one record needs beside the record: the byte before the cursor and the
/// line end.
pub(super) const ALLOWANCE_BESIDE_RECORD: u64 = 2;
/// The quotes around a text in JSON.
pub(super) const JSON_QUOTES: u64 = 2;
/// The project folders that one search looks into. Folders of old projects stay, so this is much
/// more than the number of projects in use.
pub(super) const MAX_PROJECTS: usize = 4_096;
/// The room for the fields of an input record beside the copies of its text.
pub(super) const RECORD_FIELD_BYTES: usize = 16_384;
/// Claude writes the text of one input at most three times in a record, so there is room for four
/// copies.
pub(super) const TEXT_COPIES: u64 = 4;
pub(super) const TRANSCRIPT_EXTENSION: &str = "jsonl";

// request
pub(super) const DELIVER_SOCKET: &str = "out";
/// The version of the wake and of the request.
pub(super) const PROTOCOL_VERSION: u64 = 1;
/// The files of one request.
pub(super) const REQUEST_FILES: [&str; 2] = [DELIVER_SOCKET, REQUEST_SOCKET];
pub(super) const REQUEST_SOCKET: &str = "req";
pub(super) const SUMMARY_CHARACTERS: usize = 120;
/// The start of the address of a local socket in a tool call.
pub(super) const UDS_PREFIX: &str = "uds:";
pub(super) const VERIFY_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  MESSAGE_BYTES,
    depth:  1,
    values: 8,
};

// send limit
/// The time between two messages that Claude Code 2.1.358 takes from one sender when it has no free
/// place for that sender.
const CLAUDE_INTERVAL: Duration = Duration::from_secs(2);
/// The messages of one sender that a session of Claude Code 2.1.358 takes at once. It drops each
/// further one. The session also drops a message when it has 50 messages of all senders that it did
/// not read. All senders share that limit, so the Courier cannot count it.
const CLAUDE_PLACES: u32 = 30;
/// The time after which one place of a message is free again.
pub(super) const PLACE_INTERVAL: Duration = Duration::from_secs(3);
/// The time after which each place is free again when all places are in use.
pub(super) const PLACES_WINDOW: Duration = PLACE_INTERVAL.saturating_mul(SEND_PLACES);
/// The folder of the send limit in the state root.
pub(crate) const SEND_LIMIT_FOLDER: &str = "send_limit";
pub(super) const SEND_LIMIT_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  4_096,
    depth:  1,
    values: 8,
};
/// The version of a file of the send limit.
pub(super) const SEND_LIMIT_VERSION: u64 = 1;
/// The messages that the Courier can send at once to one recipient.
pub(crate) const SEND_PLACES: u32 = 24;

/// The Courier always stays below the limit of Claude Code.
const _: () =
    assert!(SEND_PLACES < CLAUDE_PLACES && PLACE_INTERVAL.as_secs() > CLAUDE_INTERVAL.as_secs());

// session records
/// The records that one search reads. Records of processes that ended can stay, so this is much
/// more than the number of live conversations.
pub(super) const MAX_RECORDS: usize = 256;
/// The bytes of session records that one search accepts. A search reads at most one byte more,
/// which shows that the records are larger.
pub(super) const MAX_SEARCH_BYTES: u64 = 131_072;
/// A search that reads more bytes than this opens an alert to the owner. An alert to a Claude agent
/// cannot arrive above `MAX_SEARCH_BYTES`, so it opens at 3/4 of that limit.
pub(super) const NEAR_LIMIT_BYTES: u64 = MAX_SEARCH_BYTES / 4 * 3;
/// The parent processes that can have the session record of a command.
pub(super) const PARENT_STEPS: usize = 32;
pub(super) const RECORD_EXTENSION: &str = "json";
pub(super) const RECORD_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  4_096,
    depth:  8,
    values: 256,
};
/// The processes that have no parent. The system gives `0` as the parent of the first process.
pub(super) const TOP_PROCESSES: [u32; 2] = [0, 1];

// tag characters
/// The characters that Claude reads as the end of a tag.
pub(super) const CLOSERS: &str = ">˃ᐳ›≯≻⊁⋗\u{232a}❭❯❱⟩⧽〉﹀﹥＞𖼿𝈷";
/// The letters that Claude reads for other characters. A character without a letter of
/// `TAG_NAMES` is not here, because it has no effect on the search for a tag.
pub(super) const FOLDS: &[(&str, &str)] = &[
    (
        "-",
        "˗֊\u{5be}᠆‐‑‒–—―⁃⁻₋−➖⸗⸚⸺⸻⹝〜〰ー︱︲﹘﹣－ｰ\u{10d6e}\u{10ead}ˍ\u{640}\
        \u{7fa}‗‿⁀⁔︳︴﹍﹎﹏＿᐀⹀゠",
    ),
    (
        "a",
        "ªÀÁÂÃÄÅàáâãäåĀāĂăĄąǍǎǞǟǠǡǺǻȀȁȂȃȦȧɑΆΑάαАаӐӑӒӓᎪᴀᴬᵃᵅḀḁẠạẢảẤấẦầẨẩẪẫẬ\
        ậẮắẰằẲẳẴẵẶặἀἁἂἃἄἅἆἇἈἉἊἋἌἍἎἏὰ\u{1f71}ᾀᾁᾂᾃᾄᾅᾆᾇᾈᾉᾊᾋᾌᾍᾎᾏᾰᾱᾲᾳᾴᾶᾷᾸᾹᾺ\u{1fbb}ᾼₐ\u{212b}ⒶⓐⱭⲀⲁ\
        ꓮꭺＡａ\u{1ccd6}𝐀𝐚𝐴𝑎𝑨𝒂𝒜𝒶𝓐𝓪𝔄𝔞𝔸𝕒𝕬𝖆𝖠𝖺𝗔𝗮𝘈𝘢𝘼𝙖𝙰𝚊𝚨𝛂𝛢𝛼𝜜𝜶𝝖𝝰𝞐𝞪𞀰𞁑🄰",
    ),
    ("au", "㍳"),
    ("bar", "㍴"),
    (
        "c",
        "ÇçĆćĈĉĊċČčϲϹСсᏟᲃᴄᶜḈḉℂℭⅭⅽⒸⓒⲤⲥꓚꟲꮯＣｃ\u{1ccd8}𝐂𝐜𝐶𝑐𝑪𝒄𝒞𝒸𝓒𝓬\u{1d506}𝔠\
        \u{1d53a}𝕔𝕮𝖈𝖢𝖼𝗖𝗰𝘊𝘤𝘾𝙘𝙲𝚌𞀿𞁞🄫🄲",
    ),
    ("cal", "㎈"),
    ("cc", "㏄"),
    ("cd", "㏅🄭"),
    ("cm", "㎝"),
    ("cm2", "㎠"),
    ("cm3", "㎤"),
    ("da", "㍲"),
    ("dm", "㍷"),
    ("dm2", "㍸"),
    ("dm3", "㍹"),
    (
        "e",
        "ÈÉÊËèéêëĒēĔĕĖėĘęĚěȄȅȆȇȨȩΈΕέεϵЀЁЕеѐёӖӗᎬᴇᴱᵉḔḕḖḗḘḙḚḛḜḝẸẹẺẻẼẽẾếỀềỂểỄ\
        ễỆệἐἑἒἓἔἕἘἙἚἛἜἝὲ\u{1f73}Ὲ\u{1fc9}ₑℯℰⅇⒺⓔⲈⲉꓰꭼＥｅ\u{1ccda}𝐄𝐞𝐸𝑒𝑬𝒆\u{1d4a0}\u{1d4ba}\
        𝓔𝓮𝔈𝔢𝔼𝕖𝕰𝖊𝖤𝖾𝗘𝗲𝘌𝘦𝙀𝙚𝙴𝚎𝚬𝛆𝛜𝛦𝜀𝜖𝜠𝜺𝝐𝝚𝝴𝞊𝞔𝞮𝟄𞀵𞁖🄴",
    ),
    ("erg", "㋍"),
    ("ev", "㋎"),
    ("fax", "℻"),
    ("ffi", "ﬃ"),
    ("fi", "ﬁ"),
    ("fm", "㎙"),
    (
        "g",
        "ĜĝĞğĠġĢģǦǧǴǵɡɢՑցᏀᴳᵍᶢḠḡℊⒼⓖꓖꞬꮐＧｇ𐞒\u{1ccdc}𝐆𝐠𝐺𝑔𝑮𝒈𝒢\u{1d4bc}𝓖𝓰𝔊𝔤𝔾𝕘𝕲𝖌\
        𝖦𝗀𝗚𝗴𝘎𝘨𝙂𝙜𝙶𝚐🄶",
    ),
    ("gal", "㏿"),
    ("gb", "㎇"),
    ("ghz", "㎓"),
    ("gpa", "㎬"),
    ("gy", "㏉"),
    ("ha", "㏊"),
    ("hg", "㋌"),
    ("hpa", "㍱"),
    (
        "i",
        "ÌÍÎÏìíîïĨĩĪīĬĭĮįİıƖǏǐȈȉȊȋɩɪ\u{345}ΊΐΙΪίιϊІЇіїᴵᵢᶥᶦḬḭḮḯỈỉỊịἰἱἲἳἴἵἶ\
        ἷἸἹἺἻἼἽἾἿὶ\u{1f77}\u{1fbe}ῐῑῒ\u{1fd3}ῖῗῘῙῚ\u{1fdb}ⁱℐℑℹⅈⅠⅰⒾⓘⲒⲓꓲꞮＩｉ\u{1ccde}𝐈𝐢𝐼𝑖𝑰𝒊\u{1d4a4}𝒾𝓘𝓲\
        \u{1d50c}𝔦𝕀𝕚𝕴𝖎𝖨𝗂𝗜𝗶𝘐𝘪𝙄𝙞𝙸𝚒𝚤𝚰𝛊𝛪𝜄𝜤𝜾𝝞𝝸𝞘𝞲𞁌𞁨🄸",
    ),
    ("ii", "Ⅱⅱ"),
    ("iii", "Ⅲⅲ"),
    ("ij", "Ĳĳ"),
    ("in", "㏌"),
    ("iu", "㍺"),
    ("iv", "Ⅳⅳ"),
    ("ix", "Ⅸⅸ"),
    ("ka", "㎄"),
    ("kcal", "㎉"),
    ("kg", "㎏"),
    ("km", "㎞㏎"),
    ("km2", "㎢"),
    ("km3", "㎦"),
    ("kpa", "㎪"),
    ("kt", "㏏"),
    ("lm", "㏐"),
    ("ln", "㏑"),
    ("log", "㏒"),
    ("ltd", "㋏"),
    (
        "m",
        "µΜμМмᎷᴍᴹᵐḾḿṀṁṂṃₘℳⅯⅿⓂⓜⲘⲙꓟꮇＭｍ\u{1cce2}𝐌𝐦𝑀𝑚𝑴𝒎\u{1d4a8}𝓂𝓜𝓶𝔐𝔪𝕄𝕞𝕸𝖒𝖬𝗆𝗠𝗺\
        𝘔𝘮𝙈𝙢𝙼𝚖𝚳𝛭𝜧𝝡𝞛𞀻🄼",
    ),
    ("m2", "㎡"),
    ("m3", "㎥"),
    ("ma", "㎃"),
    ("mb", "㎆㏔"),
    ("mc", "🅪"),
    ("md", "🅫"),
    ("mg", "㎎"),
    ("mhz", "㎒"),
    ("mil", "㏕"),
    ("ml", "㎖"),
    ("mm", "㎜"),
    ("mm2", "㎟"),
    ("mm3", "㎣"),
    ("mol", "㏖"),
    ("mpa", "㎫"),
    ("mr", "🅬"),
    ("ms", "㎳"),
    ("mv", "㎷㎹🅋"),
    ("mw", "㎽㎿"),
    (
        "n",
        "ÑñŃńŅņŇňǸǹɴՈոᴺᶰṄṅṆṇṈṉṊṋⁿₙℕⓃⓝⲚⲛꓠＮｎ\u{1cce3}𝐍𝐧𝑁𝑛𝑵𝒏𝒩𝓃𝓝𝓷𝔑𝔫\u{1d545}𝕟\
        𝕹𝖓𝖭𝗇𝗡𝗻𝘕𝘯𝙉𝙣𝙽𝚗𝚴𝛮𝜨𝝢𝞜🄽Νν",
    ),
    ("na", "㎁"),
    ("nf", "㎋"),
    ("nj", "Ǌǋǌ"),
    ("nm", "㎚"),
    ("no", "№"),
    ("ns", "㎱"),
    ("nv", "㎵"),
    ("nw", "㎻"),
    (
        "o",
        "ºÒÓÔÕÖòóôõöŌōŎŏŐőƠơǑǒǪǫǬǭȌȍȎȏȪȫȬȭȮȯȰȱΌΟοόОоӦӧՕօᲂᴏᴼᵒṌṍṎṏṐṑṒṓỌọỎỏỐ\
        ốỒồỔổỖỗỘộỚớỜờỞởỠỡỢợὀὁὂὃὄὅὈὉὊὋὌὍὸ\u{1f79}Ὸ\u{1ff9}ₒℴⓄⓞⲞⲟꓳＯｏ\u{1cce4}𝐎𝐨𝑂𝑜𝑶𝒐𝒪\
        \u{1d4c4}𝓞𝓸𝔒𝔬𝕆𝕠𝕺𝖔𝖮𝗈𝗢𝗼𝘖𝘰𝙊𝙤𝙾𝚘𝚶𝛐𝛰𝜊𝜪𝝄𝝤𝝾𝞞𝞸𞀼𞁜🄾",
    ),
    ("ov", "㍵"),
    ("pa", "㎀㎩"),
    ("pc", "㍶"),
    ("ppm", "㏙"),
    ("pr", "㏚"),
    ("ps", "㎰"),
    ("pte", "㉐"),
    (
        "r",
        "ŔŕŖŗŘřƦȐȑȒȓʀʳᎡᏒᴿᵣṘṙṚṛṜṝṞṟℛℜℝⓇⓡꓣꭱꮢＲｒ𐞪\u{1cce7}𝐑𝐫𝑅𝑟𝑹𝒓\u{1d4ad}𝓇𝓡𝓻\
        \u{1d515}𝔯\u{1d549}𝕣𝕽𝖗𝖱𝗋𝗥𝗿𝘙𝘳𝙍𝙧𝚁𝚛🄬🅁",
    ),
    ("rad", "㎭"),
    ("rs", "₨"),
    (
        "s",
        "ŚśŜŝŞşŠšſȘșˢЅѕᏚṠṡṢṣṤṥṦṧṨṩẛₛⓈⓢꓢꜱ\u{a7f1}ꮪＳｓ\u{1cce8}𝐒𝐬𝑆𝑠𝑺𝒔𝒮𝓈𝓢𝓼𝔖𝔰𝕊\
        𝕤𝕾𝖘𝖲𝗌𝗦𝘀𝘚𝘴𝙎𝙨𝚂𝚜𞁩🅂",
    ),
    ("sd", "🅌"),
    ("sm", "℠"),
    ("sr", "㏛"),
    ("ss", "ßẞ🅍"),
    ("st", "ﬅﬆ"),
    ("sv", "㏜"),
    (
        "t",
        "ŢţŤťȚțΤτТтᎢᲄᲅᴛᵀᵗṪṫṬṭṮṯṰṱẗₜⓉⓣⲦⲧꓔꭲＴｔ\u{1cce9}𝐓𝐭𝑇𝑡𝑻𝒕𝒯𝓉𝓣𝓽𝔗𝔱𝕋𝕥𝕿𝖙𝖳𝗍𝗧𝘁𝘛\
        𝘵𝙏𝙩𝚃𝚝𝚻𝛕𝛵𝜏𝜯𝝉𝝩𝞃𝞣𝞽𞁀🅃",
    ),
    ("tel", "℡"),
    ("thz", "㎔"),
    ("tm", "™"),
    ("vi", "Ⅵⅵ"),
    ("vii", "Ⅶⅶ"),
    ("viii", "Ⅷⅷ"),
    ("wc", "🅏"),
    ("xi", "Ⅺⅺ"),
    ("xii", "Ⅻⅻ"),
];
/// Invisible and combining characters. Claude ignores them between the letters of a tag.
pub(super) const GAPS: &[RangeInclusive<char>] = &[
    '\u{0}'..='\u{8}',
    '\u{b}'..='\u{c}',
    '\u{e}'..='\u{1f}',
    '\u{7f}'..='\u{9f}',
    '\u{ad}'..='\u{ad}',
    '\u{300}'..='\u{344}',
    '\u{346}'..='\u{36f}',
    '\u{483}'..='\u{489}',
    '\u{591}'..='\u{5bd}',
    '\u{5bf}'..='\u{5bf}',
    '\u{5c1}'..='\u{5c2}',
    '\u{5c4}'..='\u{5c5}',
    '\u{5c7}'..='\u{5c7}',
    '\u{600}'..='\u{605}',
    '\u{610}'..='\u{61a}',
    '\u{61c}'..='\u{61c}',
    '\u{64b}'..='\u{65f}',
    '\u{670}'..='\u{670}',
    '\u{6d6}'..='\u{6dd}',
    '\u{6df}'..='\u{6e4}',
    '\u{6e7}'..='\u{6e8}',
    '\u{6ea}'..='\u{6ed}',
    '\u{70f}'..='\u{70f}',
    '\u{890}'..='\u{891}',
    '\u{8e2}'..='\u{8e2}',
    '\u{115f}'..='\u{1160}',
    '\u{17b4}'..='\u{17b5}',
    '\u{180b}'..='\u{180f}',
    '\u{1ab0}'..='\u{1aff}',
    '\u{1dc0}'..='\u{1dff}',
    '\u{200b}'..='\u{200f}',
    '\u{2028}'..='\u{202e}',
    '\u{2060}'..='\u{206f}',
    '\u{20d0}'..='\u{20ff}',
    '\u{3099}'..='\u{309a}',
    '\u{3164}'..='\u{3164}',
    '\u{fe00}'..='\u{fe0f}',
    '\u{fe20}'..='\u{fe2f}',
    '\u{feff}'..='\u{feff}',
    '\u{ffa0}'..='\u{ffa0}',
    '\u{fff0}'..='\u{fffb}',
    '\u{110bd}'..='\u{110bd}',
    '\u{110cd}'..='\u{110cd}',
    '\u{13430}'..='\u{1343f}',
    '\u{16fe4}'..='\u{16fe4}',
    '\u{1bca0}'..='\u{1bca3}',
    '\u{1d173}'..='\u{1d17a}',
    '\u{e0000}'..='\u{e0fff}',
];
/// The characters that Claude reads as the start of a tag.
pub(super) const OPENERS: &str = "<˂ᐸᚲ‹≮≺⊀⋖\u{2329}❬❮❰⟨⦑⦓⧼⩹⪦〈︿﹤＜𝈶≪⋘⪡⫷⟪︽";
/// The tags that text of a message must not open or close.
pub(super) const TAG_NAMES: [&str; 3] =
    ["cross-session-message", "teammate-message", "agent-message"];
