use copr_flow::{
    Scope,
    operation::{LAW, OperationProfile, ProposedOperation, evaluate},
};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::{env, fs, thread};

mod edit;
mod work;

const USAGE: &str = "Usage: morningside_seatbelt run ASSIGNED WORKER TURTLE WORLD APPROVED_WORLD [--existing-world] [--expect TEXT] [-- WORKER_ARGS...]\n       morningside_seatbelt edit ASSIGNED WORKER TURTLE WORLD TARGET APPROVED_TARGET [--existing-world] --expect TEXT [-- WORKER_ARGS...]";
const PROFILE: &str = include_str!("compartment.sb");
const COMMIT_ACTION: &str = "turtle.append";
const LIMIT: u64 = 64 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct World {
    path: PathBuf,
    existing: bool,
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.is_empty() || args == ["--help"] {
        println!("{USAGE}");
        println!("       {}", work::USAGE);
        return ExitCode::SUCCESS;
    }
    let outcome = match args.split_first() {
        Some((verb, args)) if verb == "work" => work::open(args),
        _ => run(&args),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("morningside_seatbelt: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[std::ffi::OsString]) -> Result<()> {
    let [verb, assigned, worker, turtle, world, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let (edit_target, approved, rest) = match rest {
        [approved, remaining @ ..] if verb == "run" => (None, approved, remaining),
        [target, approved, remaining @ ..] if verb == "edit" => (Some(target), approved, remaining),
        _ => return Err(USAGE.into()),
    };
    let (existing_world, rest) = match rest {
        [flag, remaining @ ..] if flag == "--existing-world" => (true, remaining),
        _ => (false, rest),
    };
    let (expected, rest) = match rest {
        [flag, value, remaining @ ..] if flag == "--expect" => (
            Some(value.to_str().ok_or("--expect requires UTF-8")?),
            remaining,
        ),
        _ => (None, rest),
    };
    let worker_args = match rest {
        [] => &[][..],
        [separator, args @ ..] if separator == "--" => args,
        _ => return Err(USAGE.into()),
    };
    if edit_target.is_some() && expected.is_none() {
        return Err("edit requires --expect with the approved replacement bytes".into());
    }

    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Err("Increment 01 requires macOS ARM64".into());
    }
    let assigned = fs::canonicalize(assigned)?;
    if !assigned.is_dir() || assigned.parent().is_none() {
        return Err("ASSIGNED must be a directory other than the filesystem root".into());
    }
    let worker = executable_path(Path::new(worker))?;
    let turtle = executable_path(Path::new(turtle))?;
    let world = world_path(Path::new(world), Some(&assigned), existing_world)?;
    let approved = canonical_target(Path::new(approved), Some(&assigned))?;
    let edit_target = edit_target
        .map(|target| canonical_target(Path::new(target), Some(&assigned)))
        .transpose()?;

    let mut input = Vec::new();
    io::stdin().take(LIMIT + 1).read_to_end(&mut input)?;
    if input.len() as u64 > LIMIT {
        return Err("worker input exceeds 64 KiB".into());
    }
    isolate_descriptors()?;
    let output = compute(&assigned, &worker, worker_args, &input)?;
    let (request, record) = std::str::from_utf8(&output)?
        .split_once('\n')
        .ok_or("expected an effect request followed by a result")?;
    if record.is_empty() || record.contains('\0') {
        return Err("Turtle requires a nonempty UTF-8 CLI record without NUL".into());
    }
    if expected.is_some_and(|expected| expected != record) {
        return Err("worker output differs from the expected bytes".into());
    }
    eprintln!("Received computation result ({} bytes)", record.len());
    if let Some(target) = edit_target {
        return edit::enact(request, record, &target, &approved, &turtle, &world);
    }
    if !authorize(request, &world.path, &approved, COMMIT_ACTION)? {
        return Err("COPR refused commitment".into());
    }
    let next_csn = world.next_csn(&turtle)?;
    let readback = commit_record(&turtle, &world, record, next_csn)?;
    io::stdout().write_all(&readback)?;
    Ok(())
}

impl World {
    fn next_csn(&self, turtle: &Path) -> Result<u64> {
        if !self.existing {
            return Ok(1);
        }
        let status = turtle_call(turtle, &self.path, "status", &[])?;
        let csn = std::str::from_utf8(&status)?
            .split_ascii_whitespace()
            .next()
            .and_then(|field| field.strip_prefix("committed_csn="))
            .ok_or("Turtle status did not report a committed CSN")?
            .parse::<u64>()?;
        csn.checked_add(1)
            .ok_or_else(|| "Turtle CSN exhausted".into())
    }
}

fn commit_record(turtle: &Path, world: &World, record: &str, next_csn: u64) -> Result<Vec<u8>> {
    let path = &world.path;
    if !world.existing {
        // A fresh world is reserved only after computation and authorization.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        #[cfg(not(unix))]
        fs::create_dir(path)?;
        turtle_call(turtle, path, "init", &[])?;
    }
    let ack = turtle_call(turtle, path, "append", &["--record", record])?;
    if ack != format!("ack csn={next_csn}\n").as_bytes() {
        return Err(
            format!("Turtle append acknowledgement differs from ack csn={next_csn}").into(),
        );
    }
    let readback = turtle_call(turtle, path, "tail", &["--n", "1"])?;
    if readback != record.as_bytes() {
        return Err("Turtle readback differs from the submitted record".into());
    }
    eprintln!(
        "Turtle ack csn={next_csn}, byte-exact readback ({} bytes)",
        readback.len()
    );
    Ok(readback)
}

fn executable_path(path: &Path) -> Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    if !path.is_file() || path.to_str().is_none() {
        return Err(format!("expected a regular executable at {}", path.display()).into());
    }
    Ok(path)
}

fn canonical_target(path: &Path, assigned: Option<&Path>) -> Result<PathBuf> {
    let name = path.file_name().ok_or("target requires a basename")?;
    let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
    let world = fs::canonicalize(parent.unwrap_or(Path::new(".")))?.join(name);
    if assigned.is_some_and(|assigned| world.starts_with(assigned)) || world.to_str().is_none() {
        return Err("effect paths must be UTF-8 and outside ASSIGNED".into());
    }
    Ok(world)
}

fn world_path(path: &Path, assigned: Option<&Path>, existing: bool) -> Result<World> {
    let world = canonical_target(path, assigned)?;
    if existing {
        let ledger = world.join("turtle/ledger/ledger.log");
        let metadata = fs::symlink_metadata(&ledger)?;
        if !metadata.is_file() || metadata.len() == 0 || fs::canonicalize(&ledger)? != ledger {
            return Err(
                "--existing-world requires an initialized Turtle ledger without symlinks".into(),
            );
        }
    } else {
        match fs::symlink_metadata(&world) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err("NEW_WORLD already exists".into()),
        }
    }
    Ok(World {
        path: world,
        existing,
    })
}

fn authorize(request: &str, path: &Path, approved: &Path, approved_action: &str) -> Result<bool> {
    let (action, target) = request
        .split_once(' ')
        .ok_or("expected an effect action and target")?;
    if path.file_name() != Some(target.as_ref()) {
        return Err("effect target differs from the caller-assigned basename".into());
    }
    let scope = Scope::new("morningside-seatbelt", "native-result");
    let profile = OperationProfile {
        scope: scope.clone(),
        action: approved_action.into(),
        target: approved
            .to_str()
            .ok_or("approved target requires UTF-8")?
            .into(),
        max_effects: 1,
    };
    let proposal = ProposedOperation {
        scope,
        action: action.into(),
        target: path
            .to_str()
            .ok_or("requested target requires UTF-8")?
            .into(),
    };
    let decision = evaluate(&profile, &proposal, 0)
        .map_err(|error| format!("COPR {LAW} could not decide: {error}"))?;
    eprintln!(
        "COPR {LAW} allowed={} reason={:?}",
        decision.allowed, decision.reason
    );
    Ok(decision.allowed)
}

#[cfg(target_os = "macos")]
fn isolate_descriptors() -> io::Result<()> {
    use std::os::raw::c_int;

    const F_SETFD: c_int = 2;
    const FD_CLOEXEC: c_int = 1;
    unsafe extern "C" {
        fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    }

    // The CLI is single-threaded here. Pipes created by Command replace descriptors 0–2.
    for entry in fs::read_dir("/dev/fd")? {
        let entry = entry?;
        if let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<c_int>().ok())
            && fd > 2
        {
            // Darwin F_SETFD takes one integer. Marking the enumerator's fd is safe too.
            if unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) } == -1 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn isolate_descriptors() -> io::Result<()> {
    Err(io::Error::other("Seatbelt requires macOS"))
}

fn compute(
    assigned: &Path,
    worker: &Path,
    args: &[std::ffi::OsString],
    input: &[u8],
) -> Result<Vec<u8>> {
    let mut child = Command::new("/usr/bin/sandbox-exec")
        .env_clear()
        .current_dir(assigned)
        .args(["-p", PROFILE, "-D"])
        .arg(format!("WORKER={}", worker.display()))
        .arg("-D")
        .arg(format!(
            "ASSIGNED={}",
            assigned.to_str().ok_or("ASSIGNED requires UTF-8")?
        ))
        .arg(worker)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| io::Error::other(format!("failed to launch Seatbelt: {error}")))?;

    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout").take(LIMIT + 1);
    let mut stderr = child.stderr.take().expect("piped stderr").take(LIMIT);

    thread::scope(|scope| {
        let send = scope.spawn(move || stdin.write_all(input));
        let diagnostics = scope.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        });
        let mut output = Vec::new();
        let received = stdout.read_to_end(&mut output);
        if received.is_err() || output.len() as u64 > LIMIT {
            let _ = child.kill();
        }
        let status = child.wait();
        let sent = send.join().expect("worker input thread");
        let diagnostics = diagnostics.join().expect("worker diagnostics thread")?;
        show_diagnostics(&diagnostics);
        let status = status?;
        received?;
        if output.len() as u64 > LIMIT {
            return Err("worker output exceeds 64 KiB".into());
        }
        if !status.success() {
            return Err(format!("Seatbelt setup or worker execution failed ({status})").into());
        }
        sent?;
        Ok(output)
    })
}

fn show_diagnostics(bytes: &[u8]) {
    for line in String::from_utf8_lossy(bytes).lines() {
        let safe: String = line
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\t')
            .collect();
        eprintln!("{safe}");
    }
}

fn turtle_call(turtle: &Path, world: &Path, verb: &str, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new(turtle)
        .env_clear()
        .arg(verb)
        .arg("--dir")
        .arg(world)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        show_diagnostics(&output.stderr);
        return Err(format!("Turtle {verb} failed for {}", world.display()).into());
    }
    Ok(output.stdout)
}
