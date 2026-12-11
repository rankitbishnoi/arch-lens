//! Deterministic Java-shaped corpus, tokenizer and the store trait shared by every backend.

pub const FILES: u32 = 50_000;
pub const FILES_PER_PKG: u32 = 25; // 2,000 packages
pub const PKGS_PER_TOP: u32 = 100; // 20 top-level containers
pub const DEFS_PER_FILE: usize = 20; // 1 class + 19 methods
pub const PACK: &str = "java@1";

const NOUNS: [&str; 200] = [
    "Order", "Article", "Account", "Invoice", "Payment", "Customer", "Product", "Cart", "Session", "Token",
    "User", "Profile", "Address", "Shipment", "Parcel", "Carrier", "Route", "Stock", "Warehouse", "Supplier",
    "Ledger", "Journal", "Entry", "Balance", "Refund", "Coupon", "Discount", "Price", "Tax", "Rate",
    "Report", "Metric", "Event", "Audit", "Policy", "Rule", "Role", "Permission", "Group", "Team",
    "Project", "Task", "Ticket", "Comment", "Thread", "Message", "Channel", "Topic", "Queue", "Job",
    "Batch", "Schedule", "Trigger", "Window", "Snapshot", "Cache", "Index", "Shard", "Replica", "Node",
    "Cluster", "Region", "Zone", "Tenant", "Plan", "Quota", "Limit", "Usage", "Bill", "Contract",
    "Asset", "Image", "Video", "Audio", "Document", "Folder", "File", "Blob", "Chunk", "Upload",
    "Download", "Feed", "Story", "Section", "Page", "Layout", "Widget", "Theme", "Style", "Font",
    "Menu", "Link", "Banner", "Campaign", "Lead", "Contact", "Deal", "Pipeline", "Stage", "Forecast",
    "Survey", "Answer", "Question", "Quiz", "Score", "Badge", "Reward", "Level", "Streak", "Goal",
    "Device", "Sensor", "Reading", "Alarm", "Signal", "Gateway", "Firmware", "Patch", "Release", "Build",
    "Commit", "Branch", "Merge", "Review", "Diff", "Hunk", "Line", "Token", "Grammar", "Parser",
    "Lexer", "Symbol", "Scope", "Module", "Package", "Crate", "Library", "Plugin", "Extension", "Hook",
    "Filter", "Mapper", "Reducer", "Codec", "Encoder", "Decoder", "Buffer", "Stream", "Socket", "Frame",
    "Packet", "Header", "Body", "Cookie", "Credential", "Secret", "Vault", "Key", "Cipher", "Digest",
    "Signature", "Cert", "Domain", "Record", "Zonefile", "Resolver", "Proxy", "Balancer", "Pool", "Worker",
    "Thread", "Lock", "Latch", "Barrier", "Future", "Promise", "Callback", "Listener", "Observer", "Subject",
    "Visitor", "Builder", "Factory", "Adapter", "Bridge", "Facade", "Registry", "Locator", "Provider", "Consumer",
    "Producer", "Publisher", "Subscriber", "Broker", "Router", "Dispatcher", "Handler", "Resource", "Entity", "Value",
];
const VERBS: [&str; 20] = [
    "get", "find", "create", "update", "delete", "save", "load", "fetch", "build", "validate",
    "parse", "render", "send", "receive", "apply", "compute", "resolve", "merge", "sync", "export",
];
const SUFFIXES: [&str; 10] = [
    "Service", "Repository", "Controller", "Handler", "Mapper", "Client", "Factory", "Validator", "Listener", "Job",
];

#[derive(Clone, Debug)]
pub struct Def {
    pub id: String,
    pub kind: u8, // 1 class, 2 method
    pub label: String,
    pub parent: String,
    pub start: u32,
    pub end: u32,
    pub sig: String,
    pub body: String,
}

pub struct Blob {
    pub hash: String,
    pub defs: Vec<Def>,
}

pub fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub fn pkg_of(f: u32) -> u32 {
    f / FILES_PER_PKG
}
pub fn top_prefix(top: u32) -> String {
    format!("src/main/java/com/acme/m{top}/")
}
pub fn class_name(f: u32) -> String {
    let i = f % FILES_PER_PKG;
    format!("{}{}{}", NOUNS[(mix(f as u64) % 200) as usize], SUFFIXES[(i % 10) as usize], i)
}
pub fn path_of(f: u32) -> String {
    let p = pkg_of(f);
    format!("{}p{}/{}.java", top_prefix(p / PKGS_PER_TOP), p, class_name(f))
}
pub fn class_id(f: u32) -> String {
    let p = pkg_of(f);
    format!("java:com.acme.m{}.p{}.{}", p / PKGS_PER_TOP, p, class_name(f))
}
pub fn blob_hash(f: u32, v: u32) -> String {
    let a = mix(((f as u64) << 16) | v as u64);
    let b = mix(a ^ 0xA5A5);
    format!("{:016x}{:016x}{:08x}", a, b, (mix(b) >> 32) as u32)
}

/// Method label for slot m of file f at version v. Version > 0 renames slot 0.
pub fn method_label(f: u32, m: u32, v: u32) -> String {
    let h = mix(((f as u64) << 8) | m as u64);
    let verb = VERBS[(h % 20) as usize];
    let noun = NOUNS[((h >> 8) % 200) as usize];
    if v > 0 && m == 0 { format!("legacy{}{}", cap(verb), noun) } else { format!("{verb}{noun}") }
}
fn cap(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
}

pub fn gen_blob(f: u32, v: u32) -> Blob {
    let cid = class_id(f);
    let cname = class_name(f);
    let mut defs = Vec::with_capacity(DEFS_PER_FILE);
    defs.push(Def {
        id: cid.clone(),
        kind: 1,
        label: cname.clone(),
        parent: format!("java:com.acme.m{}.p{}", pkg_of(f) / PKGS_PER_TOP, pkg_of(f)),
        start: 1,
        end: 400,
        sig: format!("public class {cname}"),
        body: format!("{:016x}", mix(((f as u64) << 20) | v as u64)),
    });
    for m in 0..(DEFS_PER_FILE as u32 - 1) {
        let label = method_label(f, m, v);
        let h = mix(((f as u64) << 8) | m as u64 | 0x1000);
        let ret = NOUNS[(h % 200) as usize];
        let par = NOUNS[((h >> 8) % 200) as usize];
        defs.push(Def {
            id: format!("{cid}#{label}({par})"),
            kind: 2,
            label: label.clone(),
            parent: cid.clone(),
            start: 10 + m * 20 + v,
            end: 28 + m * 20 + v,
            sig: format!("public {ret} {label}({par} {})", par.to_ascii_lowercase()),
            body: format!("{:016x}", mix(h ^ v as u64)),
        });
    }
    Blob { hash: blob_hash(f, v), defs }
}

/// The refs used by the bench. Each maps file index -> version.
pub fn version_in(refname: &str, f: u32) -> u32 {
    match refname {
        "A" => 0,
        "B" => if f % 100 == 7 { 1 } else { 0 },
        "C" => if f % 100 == 13 { 2 } else { 0 },
        "D" => 5, // every blob new: a cold index into a shared file
        _ => panic!("unknown ref {refname}"),
    }
}

/// camelCase, digit and punctuation split, lowercased, deduplicated, tokens of 2+ chars.
pub fn tokenize(s: &str, out: &mut Vec<String>) {
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if cur.len() >= 2 {
            let t = cur.to_ascii_lowercase();
            if !out.contains(&t) {
                out.push(t);
            }
        }
        cur.clear();
    };
    for c in s.chars() {
        if !c.is_ascii_alphanumeric() {
            flush(&mut cur, out);
            prev = None;
            continue;
        }
        if let Some(p) = prev {
            let boundary = (p.is_ascii_lowercase() && c.is_ascii_uppercase())
                || (p.is_ascii_digit() != c.is_ascii_digit());
            if boundary {
                flush(&mut cur, out);
            }
        }
        cur.push(c);
        prev = Some(c);
    }
    flush(&mut cur, out);
}

pub fn def_tokens(d: &Def) -> Vec<String> {
    let mut t = Vec::new();
    tokenize(&d.label, &mut t);
    tokenize(&d.sig, &mut t);
    t
}

/// Does a def match a search (exact token, or token prefix)?
pub fn matches(d: &Def, q: &str, prefix: bool) -> bool {
    def_tokens(d).iter().any(|t| if prefix { t.starts_with(q) } else { t == q })
}

pub struct Mode {
    pub sync: bool,   // synced durability (FULL / Immediate) vs relaxed (NORMAL / None)
    pub multi: bool,  // multi-process mode
    pub cache_bytes: usize,
}

pub trait Store {
    fn name(&self) -> &'static str;
    /// One transaction: insert blobs not yet present, then upsert ref entries (ref, path, hash).
    fn write_batch(&mut self, blobs: &[Blob], refs: &[(String, String, String)]);
    /// One transaction: copy a ref's file list to a new name.
    fn copy_ref(&mut self, from: &str, to: &str);
    /// Make every earlier relaxed commit durable (redb Durability::None needs this).
    fn flush(&mut self);
    /// Delete a ref and every blob no other ref points at. Returns blobs freed.
    fn delete_ref(&mut self, r: &str) -> u64;
    /// Give free space back to the file system.
    fn reclaim(&mut self);
    fn integrity(&mut self) -> Result<(), String>;
    fn blob_count(&self) -> u64;
    /// Counts (classes, methods) for files under a path prefix in a ref.
    fn summary(&self, r: &str, prefix: &str) -> (u64, u64);
    fn children(&self, r: &str, parent: &str) -> Vec<String>;
    fn symbol(&self, r: &str, name: &str) -> Vec<String>;
    /// Unranked, id order, top 50.
    fn search(&self, r: &str, q: &str, prefix: bool) -> Vec<String>;
}

pub const SEARCH_LIMIT: usize = 50;

pub fn noun_token(i: usize) -> String {
    NOUNS[i % 200].to_ascii_lowercase()
}
pub fn random_label(rng: &mut fastrand::Rng) -> String {
    let f = rng.u32(0..FILES);
    method_label(f, rng.u32(1..19), 0)
}
