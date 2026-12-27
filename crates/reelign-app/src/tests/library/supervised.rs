use super::*;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    thread,
    time::{Duration, Instant},
};

fn script(root: &Path, name: &str, body: &str) -> io::Result<PathBuf> {
    let path = root.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    Ok(path)
}

fn wait(condition: &dyn Fn() -> bool) {
    // Starting the app takes many seconds while other builds keep the disk busy. This has to stay
    // shorter than the probe below sleeps, and than the 30 seconds after which the app stops one.
    // Otherwise a probe that nothing stopped on quit goes unnoticed.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "worker did not reach expected state"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

// Fail before claiming anything, with a barrier for settings or queue changes.
fn failing_desktop(root: &Path, name: &str) -> io::Result<Backend> {
    let launcher = script(
        root,
        name,
        r#"
dir=${0%/*}
echo "${0##*/} $REELIGN_DESKTOP_CHECKS" >> "$dir/attempts"
echo "$$" > "$dir/pid"
while [ -e "$dir/hold" ]; do sleep .02; done
exit 1"#,
    )?;
    Backend::launch(root.into(), Some(launcher))
}

#[test]
fn competing_desktop_cannot_take_over_a_startup_retry() -> Result<(), Box<dyn std::error::Error>> {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Film.mp4"), [])?;
    let log = root.join("attempts");
    let first = failing_desktop(root, "first")?;
    let library = first.send(Command::Add(vec![media.path().into()]))?;
    fs::write(root.join("hold"), [])?;
    first.send(queue(&library))?;
    wait(&|| fs::read_to_string(root.join("pid")).is_ok_and(|s| !s.is_empty()));
    let pid = fs::read_to_string(root.join("pid"))?;
    first
        .runtime
        .block_on(first.set_check_limit(parse_check_limit("2")?))?;
    fs::remove_file(root.join("hold"))?;
    // Start the competitor in the retry gap, once the first process has
    // been reaped. It must not get a turn between the two failures.
    wait(&|| !Path::new("/proc").join(pid.trim()).exists());
    // Attempt the lock directly too, before any delay booting the second desktop.
    assert!(try_launch_guard(&root.join("worker.lock"))?.is_none());
    let second = failing_desktop(root, "second")?;
    // It supervises checks once its window has the library.
    second.send(Command::List)?;
    wait(&|| fs::read_to_string(&log).is_ok_and(|s| s.lines().count() >= 2));
    assert_eq!(fs::read_to_string(&log)?, "first 1\nfirst 2\n");
    wait(&|| second.send(Command::List).is_ok_and(|c| !c.active));
    let failed = first.send(Command::List)?;
    assert_eq!(counts(&failed), [0, 0, 0, 1]);
    assert!(
        failed.items[0].editions[0]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("Worker stopped"))
    );
    assert_eq!(fs::read_to_string(&log)?, "first 1\nfirst 2\n");
    Ok(())
}

#[test]
fn resumed_requests_get_their_own_startup_retry() -> Result<(), Box<dyn std::error::Error>> {
    let data = tempfile::tempdir()?;
    let root = data.path();
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Film.mp4"), [])?;
    let log = root.join("attempts");
    let desktop = failing_desktop(root, "launch")?;
    let library = desktop.send(Command::Add(vec![media.path().into()]))?;
    fs::write(root.join("hold"), [])?;
    desktop.send(queue(&library))?;
    wait(&|| log.exists());
    desktop.send(Command::Cancel)?;
    desktop.send(Command::Resume)?;
    fs::remove_file(root.join("hold"))?;
    wait(&|| desktop.send(Command::List).is_ok_and(|c| !c.active));
    assert_eq!(counts(&desktop.send(Command::List)?), [0, 0, 0, 1]);
    assert_eq!(fs::read_to_string(log)?.lines().count(), 3);
    Ok(())
}

#[test]
fn waiting_checks_start_once_the_window_has_its_library() -> Result<(), Box<dyn std::error::Error>>
{
    let data = tempfile::tempdir()?;
    let media = tempfile::tempdir()?;
    fs::write(media.path().join("Film.mp4"), [])?;
    let backend = Backend::start_in(data.path().into())?;
    let library = backend.send(Command::Add(vec![media.path().into()]))?;
    backend.send(queue(&library))?;
    drop(backend);

    let log = data.path().join("attempts");
    let desktop = failing_desktop(data.path(), "launch")?;
    thread::sleep(Duration::from_millis(500));
    assert!(!log.exists());
    desktop.send(Command::List)?;
    wait(&|| log.exists());
    Ok(())
}

#[test]
#[ignore = "requires REELIGN_BIN pointing at a Linux desktop build"]
fn supervised_worker_uses_saved_limit_and_releases_probes_on_quit()
-> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let media = root.join("media");
    let probes = root.join("probes");
    fs::create_dir(&media)?;
    fs::create_dir(&probes)?;
    for n in 1..=24 {
        fs::write(media.join(format!("Harbor.S01E{n:02}.mp4")), [])?;
    }

    // Change XDG_DATA_HOME and PATH only in our child, never in the test process.
    symlink(
        fs::canonicalize(std::env::var("REELIGN_BIN")?)?,
        root.join("desktop"),
    )?;
    let launcher = script(
        &root,
        "launch",
        r#"
export XDG_DATA_HOME="${0%/*}"
export PATH="$XDG_DATA_HOME:$PATH"
if [ -n "$REELIGN_DESKTOP_CHECKS" ]; then
    echo "$$" > "$XDG_DATA_HOME/worker"
    echo "$REELIGN_DESKTOP_CHECKS" >> "$XDG_DATA_HOME/counts"
    while [ -e "$XDG_DATA_HOME/hold" ]; do sleep .02; done
fi
exec "$XDG_DATA_HOME/desktop" "$@""#,
    )?;
    script(
        &root,
        "ffprobe",
        r#"
# A manual competitor must never get this far. Fail fast if it does.
[ -n "$REELIGN_DESKTOP_CHECKS" ] || exit 1
# At the start of each replacement probe, sample the old tools before
# reporting this probe to the test. Zombies have already stopped reading.
if [ -f "$XDG_DATA_HOME/old" ]; then
    while read -r old; do
        if [ -e "/proc/$old/stat" ] && read -r pid name state rest < "/proc/$old/stat" && [ "$state" != Z ]; then
            echo "$old" >> "$XDG_DATA_HOME/overlap"
        fi
    done < "$XDG_DATA_HOME/old"
fi
# Appear only with the content, because the test reads each probe as soon as it sees it.
echo "$REELIGN_DESKTOP_CHECKS" > "$XDG_DATA_HOME/probe.$$"
mv "$XDG_DATA_HOME/probe.$$" "$XDG_DATA_HOME/probes/$$"
exec sleep 60"#,
    )?;

    let start = || Backend::launch(root.join("reelign"), Some(launcher.clone()));
    let stopped = |pid: &std::ffi::OsStr| {
        let proc = Path::new("/proc").join(pid).join("cmdline");
        fs::read(proc).ok().is_none_or(|data| data.is_empty())
    };
    let expect_probes_stopped = || -> io::Result<()> {
        for entry in fs::read_dir(&probes)? {
            let entry = entry?;
            wait(&|| stopped(&entry.file_name()));
            fs::remove_file(entry.path())?;
        }
        Ok(())
    };
    let backend = start()?;
    let library = backend.send(Command::Add(vec![media]))?;
    // Stall the first launch after argv capture but before its queue snapshot.
    let hold = root.join("hold");
    let launches = root.join("counts");
    fs::write(&hold, [])?;
    backend.send(queue(&library))?;
    wait(&|| fs::read_to_string(&launches).is_ok_and(|s| s == "1\n"));
    let parallel = 20;
    backend
        .runtime
        .block_on(backend.set_check_limit(parse_check_limit(&parallel.to_string())?))?;
    backend.send(Command::Cancel)?;
    backend.send(Command::Resume)?;
    fs::remove_file(hold)?;
    wait(&|| fs::read_dir(&probes).is_ok_and(|list| list.count() >= parallel));
    assert_eq!(fs::read_to_string(&launches)?, "1\n20\n");
    for probe in fs::read_dir(&probes)? {
        assert_eq!(fs::read_to_string(probe?.path())?, "20\n");
    }
    let running = backend.send(Command::List)?;
    assert_eq!(counts(&running)[1], parallel);
    let manual = || {
        std::process::Command::new(&launcher)
            .args(["queue:work", "--stop-when-empty"])
            .status()
    };
    assert_eq!(manual()?.code(), Some(75));
    backend
        .runtime
        .block_on(backend.set_check_limit(NonZeroU16::MIN))?;
    assert_eq!(backend.send(Command::List)?, running);
    drop(backend);
    expect_probes_stopped()?;

    let backend = start()?;
    backend.send(Command::List)?;
    wait(&|| fs::read_dir(&probes).is_ok_and(|list| list.count() > 0));
    assert_eq!(counts(&backend.send(Command::List)?), [23, 1, 0, 0]);
    backend
        .runtime
        .block_on(backend.set_check_limit(parse_check_limit(&parallel.to_string())?))?;
    assert_eq!(counts(&backend.send(Command::List)?), [23, 1, 0, 0]);
    backend.send(Command::Cancel)?;
    backend.send(Command::Resume)?;
    wait(&|| fs::read_dir(&probes).is_ok_and(|list| list.count() > parallel));
    assert_eq!(counts(&backend.send(Command::List)?)[1], parallel);
    // Kill only this supervisor's worker. All its tools must stop before
    // the replacement begins probing the four remaining videos.
    let worker = fs::read_to_string(root.join("worker"))?
        .trim()
        .parse::<i32>()?;
    let old = fs::read_dir(&probes)?
        .map(|entry| Ok(format!("{}\n", entry?.file_name().to_string_lossy())))
        .collect::<io::Result<String>>()?;
    fs::write(root.join("old"), &old)?;
    // Pause the desktop's sole runtime thread before worker death. The
    // worker lock will be free while the old supervisor still owes cleanup.
    let (ready, started) = std::sync::mpsc::channel();
    let (resume, paused) = std::sync::mpsc::channel();
    let barrier = backend.runtime.spawn(async move {
        let _ = ready.send(());
        paused.recv_timeout(Duration::from_secs(60))
    });
    started.recv_timeout(Duration::from_secs(20))?;
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(worker).ok_or("invalid PID")?,
        rustix::process::Signal::KILL,
    )?;
    let worker_lock = root.join("reelign/worker.lock");
    wait(&|| {
        File::open(&worker_lock)
            .and_then(try_lock)
            .is_ok_and(|lock| lock.is_some())
    });
    let before = fs::read(&launches)?;
    let competitor = start()?;
    assert_eq!(counts(&competitor.send(Command::List)?), [4, 20, 0, 0]);
    assert_eq!(manual()?.code(), Some(75));
    assert_eq!(fs::read(&launches)?, before);
    // Keep attribution blocked through a full retry by the other desktop.
    // Even after the old readers stop, neither launcher may take the queue.
    let app = competitor
        .runtime
        .block_on(boot(root.join("reelign")))
        .map_err(Error::from)?;
    competitor
        .runtime
        .block_on(app.scope(async || {
            db::query!(
                "CREATE TRIGGER delay_attribution BEFORE UPDATE OF state ON editions
            WHEN NEW.state = 'blocked' BEGIN SELECT RAISE(ABORT, 'busy'); END"
            )
            .statement()
            .await
        }))
        .map_err(Error::from)?;
    resume.send(())?;
    backend.runtime.block_on(barrier)??;
    wait(&|| old.lines().all(|pid| stopped(pid.as_ref())));
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(manual()?.code(), Some(75));
    assert_eq!(fs::read(&launches)?, before);
    assert_eq!(counts(&competitor.send(Command::List)?), [4, 20, 0, 0]);
    competitor
        .runtime
        .block_on(app.scope(async || {
            db::query!("DROP TRIGGER delay_attribution")
                .statement()
                .await
        }))
        .map_err(Error::from)?;
    drop(app);
    wait(&|| fs::read_dir(&probes).is_ok_and(|list| list.count() == old.lines().count() + 4));
    assert!(
        !root.join("overlap").exists(),
        "replacement overlapped old probes"
    );
    let recovered = backend.send(Command::List)?;
    assert_eq!(counts(&recovered), [0, 4, 0, 20]);
    for item in &recovered.items {
        let edition = &item.editions[0];
        if edition.state == EditionState::Blocked {
            assert!(
                edition
                    .error
                    .as_deref()
                    .is_some_and(|err| err.contains("Worker stopped"))
            );
        }
    }
    let paused = backend.send(Command::Cancel)?;
    assert!(paused.paused && !paused.active);
    expect_probes_stopped()?;
    drop(competitor);
    drop(backend);
    assert_eq!(start()?.send(Command::List)?, paused);
    Ok(())
}
