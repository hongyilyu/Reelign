"""Break one rule at a time and see whether a test notices. Only for Linux.

RULES is a file with a Python list. Each rule has a name, a file, the old text and the new text:

    [
        ("a guess is called one", "crates/reelign-app/src/catalog/verdict.rs",
         "targets.iter().filter(fits)", "open.iter().filter(fits)"),
        ("a text of several lines", "crates/reelign-app/src/text.rs", r'''first
    second''', r'''other'''),
    ]

The exit code is 0 only if a test caught every rule.
"""

import argparse
import ast
import asyncio
import json
import os
from pathlib import Path
import re
import signal
from subprocess import DEVNULL, PIPE, STDOUT, run
import sys
import tempfile

REPO = Path(__file__).resolve().parent.parent
CP = ["cp", "-a", "--reflink=auto"]
# Copies are built at the path of the checkout. At another path the compiler would throw away what it
# kept from earlier builds, over a minute of work for each copy.
MOUNT = ["unshare", "-rm", "sh", "-c", 'mount --bind "$0" "$1" && cd "$1" && shift && exec "$@"']
# Says when a command has ended. Its output stays open if a test leaves something running.
ENDED = "The command ended with code "
WATCH = ["sh", "-c", '"$@"; echo "$0$?"', ENDED]


class NoAnswer(Exception):
    pass


def copy(source, to):
    (to / "target").mkdir(parents=True)
    run([*CP, *[p for p in source.iterdir() if p.name not in (".git", "target")], to], check=True)
    built = source / "target/debug"
    if source == clean:
        # Links to what never changes save reading gigabytes from the disk again for each copy. Only
        # locks and the results of our own crates are written again. The compiler itself uses links in
        # its incremental folder, so it does not change files there.
        run(["cp", "-al", built, to / "target"], check=True)
        own = ["-path", "*reelign*", "!", "-path", "./incremental/*", "-o", "-name", "*lock"]
        run(["find", ".", "-type", "f", "(", *own, ")", "-exec", *CP, "--remove-destination", "--parents",
             "-t", to / "target/debug", "{}", "+"], cwd=built, check=True)
    elif built.exists():
        run([*CP, built, to / "target"], check=True)


def count(file, text):
    source = file.startswith("crates/") and file.endswith(".rs") and ".." not in file
    return (clean / file).read_text().count(text) if source and (clean / file).is_file() else 0


async def start(command, root, folder, until=None):
    """Runs a command to its end, or stops it at a line with the text `until`."""
    env = {"CARGO_TARGET_DIR": f"{root}/target", "REELIGN_BIN": f"{root}/target/debug/reelign"}
    child = await asyncio.create_subprocess_exec(
        *WATCH, *map(str, command), cwd=folder, env={**os.environ, **env}, stdin=DEVNULL, stdout=PIPE,
        stderr=STDOUT, start_new_session=True, limit=1 << 26)
    code, output = -1, []
    try:
        async for line in child.stdout:
            text, ended, number = line.decode(errors="replace").rstrip().partition(ENDED)
            if ended:
                code = int(number)
            if text:
                output.append(text)
            if ended or until and until in text:
                break
    finally:
        # By session, because some tests put what they start into a process group of its own.
        run(["pkill", "-KILL", "-s", str(child.pid)])
        await child.wait()
    return code, output


async def cargo(root, *command):
    """Returns the test programs. For a broken rule only the new ones, the others do not contain it."""
    seen, mount = (REPO, [*MOUNT, root, REPO]) if MOUNT else (root, [])
    command = [*mount, "cargo", *command, "--locked", "--quiet", "--message-format=json"]
    code, output = await start(command, seen, root)
    found = [json.loads(line) for line in output if line.startswith("{")]
    if code:
        errors = [m["message"]["message"] for m in found if m.get("message", {}).get("level") == "error"]
        raise NoAnswer(f"does not compile: {[*errors, *output, code][0]}")
    return [[Path(m[key]).relative_to(seen) for key in ("executable", "manifest_path")] for m in found
            if m.get("executable") and m["profile"]["test"] and (root == clean or not m["fresh"])]


async def failing(root, program, *kind):
    """Finds the tests that fail here, also by themselves, but not with the unbroken code."""
    def test(root, *args, until=None):
        path, manifest = program
        return start([root / path, *args], root, (root / manifest).parent, until)

    skip = [word for text in options.skip for word in ("--skip", text)]
    finished, selected = set(), skip
    while selected:
        # One test is enough for a broken rule, but the unbroken code deserves a full list.
        code, output = await test(root, *kind, *selected, until=None if root == clean else "... FAILED")
        results = dict(re.findall(r"test (\S+).* \.\.\. (\w+)", "\n".join(output)))
        failed = [name for name in results if results[name] == "FAILED"]
        if code and not failed:
            raise NoAnswer(f"a test program broke off with code {code}: {output[-1]}")
        for name in failed:
            # Twice, because a busy computer can make a test fail for a moment.
            alone = ["--exact", "--include-ignored", name]
            codes = [(await test(place, *alone))[0] for place in (root, clean, root)]
            if [code != 0 for code in codes] == [True, root == clean, True]:
                yield name
        # Go on with the tests that were stopped or did not start yet.
        finished |= results.keys()
        listed = (await test(root, "--list", *kind, *skip))[1] if failed else []
        left = {line[:-6] for line in listed if line.endswith(": test")} - finished
        selected = ["--exact", *left] if left else None


async def answer(root, crate, programs):
    # The app is selected too. Cargo picks features for all selected crates together, and without the
    # app it would build 130 other crates again.
    own = ["-p", crate, "-p", "reelign-ui"]
    steps = [] if crate == "reelign-ui" else [[*own, "--lib"], [*own, "--test", "*"]]
    for step in [*steps, ["--workspace"]]:
        for program in await cargo(root, "test", "--no-run", *step):
            async for name in failing(root, program):
                return f"caught by {name}"
    if not options.ignored:
        return "missed by the normal tests"
    # All programs, also the unchanged ones: their ignored tests can start the app, which has changed.
    await cargo(root, "build", "-p", "reelign-ui")
    for program in programs:
        async for name in failing(root, program, "--ignored"):
            return f"caught by {name}, an ignored test"
    return "missed by the normal and the ignored tests"


async def work(root, waiting, programs):
    caught = 0
    for name, file, old, new in waiting:
        text = (root / file).read_text()
        (root / file).write_text(text.replace(old, new))
        try:
            result = await asyncio.wait_for(answer(root, Path(file).parts[1], programs), options.limit)
        except asyncio.TimeoutError:
            result = f"no answer within {options.limit} s"
        except NoAnswer as reason:
            result = str(reason)
        # This gives the file a new time too. With the old one cargo would keep the broken build.
        (root / file).write_text(text)
        caught += result.startswith("caught")
        print(f"{name}: {result}", flush=True)
    return caught


async def main():
    programs = await cargo(clean, "test", "--no-run", "--workspace")
    if options.ignored:
        await cargo(clean, "build", "-p", "reelign-ui")
    copies = [clean.with_name(str(n)) for n in range(min(options.workers, len(rules)))]
    copying = asyncio.gather(*[asyncio.to_thread(copy, clean, root) for root in copies])
    kinds = [[], ["--ignored"]] if options.ignored else [[]]
    bad = [name for kind in kinds for program in programs async for name in failing(clean, program, *kind)]
    if bad:
        sys.exit("\n  ".join(["These tests fail without a broken rule. Repair them or use --skip:", *bad]))
    await copying
    waiting = iter(rules)
    caught = sum(await asyncio.gather(*[work(root, waiting, programs) for root in copies]))
    print(f"{caught} of {len(rules)} rules caught", flush=True)
    return caught < len(rules)


parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
parser.add_argument("rules", metavar="RULES", type=Path)
parser.add_argument("--ignored", action="store_true", help="try the ignored tests if no other test notices")
parser.add_argument("--skip", action="append", default=["ai::trial"], metavar="TEST")
parser.add_argument("--workers", type=int, default=4)
parser.add_argument("--limit", type=int, default=1200, help="seconds for each rule")
options = parser.parse_args()
rules = ast.literal_eval(options.rules.read_text())
signal.signal(signal.SIGTERM, signal.default_int_handler)
(REPO / "target").mkdir(exist_ok=True)
# The copies are inside target, where git does not look and where they can share data with the checkout.
# The tests get another folder, because some of them need a short path.
with tempfile.TemporaryDirectory(prefix="break-rules-", dir=REPO / "target") as folder, \
        tempfile.TemporaryDirectory(prefix="break-rules-") as os.environ["TMPDIR"]:
    clean = Path(folder).resolve() / "clean"
    copy(REPO, clean)
    wrong = [f"{name}: {n} times" for name, file, old, _ in rules if (n := count(file, old)) != 1]
    if wrong:
        sys.exit("\n  ".join(["The old text has to be exactly once in a Rust file below crates:", *wrong]))
    if run([*MOUNT, clean, REPO, "true"], stderr=DEVNULL).returncode:
        MOUNT = None
    try:
        sys.exit(asyncio.run(main()))
    except NoAnswer as reason:
        sys.exit(f"The unbroken code: {reason}")
