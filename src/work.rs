use crate::{
    COMMIT_ACTION, Result, World, authorize, commit_record, compute, executable_path,
    isolate_descriptors, turtle_call, world_path,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const USAGE: &str = "morningside_seatbelt work WORLD TURTLE";
const HELP: &str = "\
history [END_CSN]   Show up to ten records, newest first
show CSN            Read an exact historical record
tool PATH           Choose a trusted native executable
assign [CSN ...]    Replace the selection staged as files named csn-N
compute [ARG ...]   Run the tool with these whitespace-separated arguments
retain              Approve and retain the displayed result
quit                Close the world";

pub(super) fn open(args: &[OsString]) -> Result<()> {
    let [world, turtle] = args else {
        return Err(USAGE.into());
    };
    let world = world_path(Path::new(world), None, true)?;
    let turtle = executable_path(Path::new(turtle))?;
    let mut session = Session {
        world,
        turtle,
        tool: None,
        selected: Vec::new(),
        pending: None,
    };
    println!("Opened {:?} at CSN {}", session.world.path, session.head()?);
    println!("{HELP}");

    let stdin = io::stdin();
    let mut line = String::new();
    loop {
        print!("work> ");
        io::stdout().flush()?;
        line.clear();
        if stdin.read_line(&mut line)? == 0 || line.trim() == "quit" {
            return Ok(());
        }
        let (command, args) = line
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((line.trim(), ""));
        if let Err(error) = session.command(command, args.trim()) {
            eprintln!("work: {error}");
        }
    }
}

struct Session {
    world: World,
    turtle: PathBuf,
    tool: Option<PathBuf>,
    selected: Vec<u64>,
    pending: Option<String>,
}

impl Session {
    fn command(&mut self, command: &str, args: &str) -> Result<()> {
        match command {
            "" => {}
            "help" => println!("{HELP}"),
            "history" => self.history(args)?,
            "show" => print_record(&self.read(parse_csn(args)?)?),
            "tool" => {
                let path = executable_path(Path::new(args))?;
                #[cfg(unix)]
                if fs::metadata(&path)?.permissions().mode() & 0o111 == 0 {
                    return Err("tool requires an executable file".into());
                }
                println!("Tool {:?}", path);
                self.tool = Some(path);
                self.pending = None;
            }
            "assign" => {
                let mut selected = args
                    .split_whitespace()
                    .map(parse_csn)
                    .collect::<Result<Vec<_>>>()?;
                selected.sort_unstable();
                selected.dedup();
                let head = self.head()?;
                if selected.last().is_some_and(|&csn| csn > head) {
                    return Err("selection includes a CSN beyond the current history".into());
                }
                println!("Assigned CSNs {selected:?}");
                self.selected = selected;
                self.pending = None;
            }
            "compute" => self.compute(args)?,
            "retain" if args.is_empty() => self.retain()?,
            _ => return Err("unknown command or invalid arguments; enter help".into()),
        }
        Ok(())
    }

    fn head(&self) -> Result<u64> {
        Ok(self.world.next_csn(&self.turtle)? - 1)
    }

    fn read(&self, csn: u64) -> Result<Vec<u8>> {
        turtle_call(
            &self.turtle,
            &self.world.path,
            "tail",
            &["--csn", &csn.to_string(), "--raw"],
        )
    }

    fn history(&self, args: &str) -> Result<()> {
        let head = self.head()?;
        if head == 0 {
            println!("No retained records.");
            return Ok(());
        }
        let end = if args.is_empty() {
            head
        } else {
            parse_csn(args)?
        };
        if end > head {
            return Err(format!("latest retained CSN is {head}").into());
        }
        for csn in (end.saturating_sub(9).max(1)..=end).rev() {
            let record = self.read(csn)?;
            let preview = String::from_utf8_lossy(&record);
            let mut chars = preview.chars();
            let first: String = chars.by_ref().take(100).collect();
            let suffix = if chars.next().is_some() { "…" } else { "" };
            println!("{csn}  {first:?}{suffix}  ({} bytes)", record.len());
        }
        Ok(())
    }

    fn compute(&mut self, args: &str) -> Result<()> {
        self.pending = None;
        if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            return Err("contained computation requires macOS ARM64".into());
        }
        let tool = self.tool.as_deref().ok_or("choose a tool first")?;
        let assigned = Staging::new()?;
        for &csn in &self.selected {
            let path = assigned.0.join(format!("csn-{csn}"));
            fs::write(&path, self.read(csn)?)?;
            #[cfg(unix)]
            fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
        }
        let args: Vec<OsString> = args.split_whitespace().map(OsString::from).collect();
        isolate_descriptors()?;
        let record = String::from_utf8(compute(&assigned.0, tool, &args, &[])?)?;
        if record.is_empty() || record.contains('\0') {
            return Err("tool stdout must be nonempty UTF-8 without NUL".into());
        }
        println!("Proposed record for {:?}", self.world.path);
        print_record(record.as_bytes());
        println!("Enter retain to authorize these bytes.");
        self.pending = Some(record);
        Ok(())
    }

    fn retain(&mut self) -> Result<()> {
        let record = self.pending.as_deref().ok_or("compute a result first")?;
        let ledger = self.world.path.join("turtle/ledger/ledger.log");
        let lock = File::open(ledger)?;
        lock.try_lock()?;
        let path = &self.world.path;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("world needs a UTF-8 name")?;
        let request = format!("{COMMIT_ACTION} {name}");
        if !authorize(&request, path, path, COMMIT_ACTION)? {
            return Err("COPR refused commitment".into());
        }
        let next = self.world.next_csn(&self.turtle)?;
        let readback = commit_record(&self.turtle, &self.world, record, next);
        self.pending = None;
        readback.map_err(|error| {
            format!("retention unresolved; check history at CSN {next}: {error}")
        })?;
        println!("Retained CSN {next}.");
        Ok(())
    }
}

fn parse_csn(value: &str) -> Result<u64> {
    let csn = value
        .parse::<u64>()
        .map_err(|_| "expected a positive CSN")?;
    if csn == 0 {
        return Err("expected a positive CSN".into());
    }
    Ok(csn)
}

fn print_record(record: &[u8]) {
    match std::str::from_utf8(record) {
        Ok(value) => println!("{value:?} ({} bytes)", record.len()),
        Err(_) => {
            print!("hex ");
            for byte in record {
                print!("{byte:02x}");
            }
            println!(" ({} bytes)", record.len());
        }
    }
}

struct Staging(PathBuf);

impl Staging {
    fn new() -> Result<Self> {
        let output = Command::new("/usr/bin/mktemp")
            .args(["-d", "/private/tmp/morningside-work.XXXXXXXX"])
            .output()?;
        if !output.status.success() {
            return Err("could not create a private assignment directory".into());
        }
        let path = std::str::from_utf8(&output.stdout)?.trim_end_matches('\n');
        Ok(Self(PathBuf::from(path)))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
