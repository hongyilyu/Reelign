"""Build local spoken-video fixtures and record the inserted sample boundaries."""

from array import array
import json
from pathlib import Path
from random import Random
from subprocess import run
import wave


def ffmpeg(*args):
    run(["ffmpeg", "-nostdin", "-v", "error", *args], check=True)


def timestamp(ms):
    seconds, ms = divmod(round(ms), 1000)
    return f"{seconds // 3600:02}:{seconds // 60 % 60:02}:{seconds % 60:02},{ms:03}"


def make_audio():
    sentences = [
        "Can you hear that?",
        "The wind is picking up again.",
        "Was the bridge still open when you left?",
        "No.",
        "I took the last train out of the city.",
        "Do you remember the first time we came here?",
        "We got lost.",
        "We were trying to find the lighthouse.",
        "The old man at the harbor gave us a map.",
        "You still have it?",
        "It's tucked inside a book somewhere.",
        "Come on.",
    ]
    rng = Random(14)
    rate = 22050
    pcm = array("h", [0]) * (5 * rate)
    intervals = []
    for i, text in enumerate(sentences * 6):
        voice = ["en-us", "en-gb"][i % 2]
        run(["espeak-ng", "-v", voice, "-s", str(rng.randrange(142, 180)),
             "-w", "fragment.wav", text], check=True)
        with wave.open("fragment.wav") as wav:
            assert wav.getframerate() == rate and wav.getnchannels() == 1
            audio = array("h", wav.readframes(wav.getnframes()))
        first = next(j for j, x in enumerate(audio) if abs(x) > 300)
        tail = next(j for j, x in enumerate(reversed(audio)) if abs(x) > 300)
        start = len(pcm)
        pcm.extend(audio[first:len(audio) - tail])
        intervals.append([round(n * 1000 / rate) for n in (start, len(pcm))])
        pcm.extend(array("h", [0]) * rng.randrange(7800, 74600))
    pcm.extend(array("h", [0]) * (4 * rate))
    with wave.open("speech.wav", "wb") as wav:
        wav.setparams((1, 2, rate, len(pcm), "NONE", "not compressed"))
        wav.writeframes(pcm.tobytes())
    Path("times.json").write_text(json.dumps(intervals))
    return intervals


def subtitles(intervals):
    variants = {
        "early": lambda t: t - 1300,
        "late": lambda t: t + 2700,
        "fast": lambda t: t * 24 / 25 + 960,
        "slow": lambda t: t * 25 / 24 - 924,
        "cut": lambda t: t + 3200 * (t >= intervals[len(intervals) // 2][0]),
        "Show.S01E03": lambda t: t + 500,
    }
    for name, transform in variants.items():
        with open(f"{name}.srt", "w", encoding="utf-8") as output:
            for i, (a, b) in enumerate(intervals, 1):
                start, end = timestamp(transform(a)), timestamp(transform(b))
                output.write(f"{i}\n{start} --> {end}\nLine {i}\n对白\n\n")
    Path("bad.srt").write_text("1\n00:00:72,000 --> 00:00:04,000\nInvalid\n")


if __name__ == "__main__":
    subtitles(make_audio())
    ffmpeg("-f", "lavfi", "-i", "color=s=160x90:r=2", "-i", "speech.wav",
           "-c:v", "mpeg4", "-c:a", "aac", "-shortest", "Show.S01E02.mp4")
    ffmpeg("-i", "Show.S01E02.mp4", "-an", "-c:v", "copy", "silent.mp4")
    ffmpeg("-i", "silent.mp4", "-f", "lavfi", "-i", "anullsrc=r=8000:cl=mono:d=150",
           "-itsoffset", "0.750", "-i", "speech.wav", "-map", "0:v", "-map", "1:a",
           "-map", "2:a", "-c:v", "copy", "-c:a", "flac", "-disposition:a:0", "default",
           "-disposition:a:1", "0", "-metadata:s:a:1", "title=Dialogue", "dual.mkv")
    labeled = Path("late.srt").read_text().replace("Line 1\n", "<Whispering> Line 1\n")
    Path("labeled.srt").write_text(labeled)
    ffmpeg("-i", "Show.S01E02.mp4", "-i", "labeled.srt", "-map", "0", "-map", "1",
           "-c", "copy", "-metadata:s:s:0", "language=zho", "embedded.mkv")
    # A second track has a scene edit. Keep enough shared starts for a review estimate.
    times = json.loads(Path("times.json").read_text())
    # Tight caption breaks hide a local edit in an occupancy-only match.
    with open("rapid.srt", "w", encoding="utf-8") as out:
        for i, (a, b) in enumerate(times[:36]):
            delay = 2300 if 24 <= i < 35 else 1500
            if 24 <= i < 34:
                b = times[i + 1][0] - 50
            out.write(f"{i + 1}\n{timestamp(a + delay)} --> {timestamp(b + delay)}\nLine {i + 1}\n对白\n\n")
    with open("edit.srt", "w", encoding="utf-8") as out:
        for i, (a, b) in enumerate(times):
            delay = 1500 if i < len(times) // 2 else 2500
            out.write(f"{i + 1}\n{timestamp(a + delay)} --> {timestamp(b + delay)}\nEdit {i}\n\n")
    Path("invalid.srt").write_text(labeled.replace("Line 21", "BadUTF8"))
    ffmpeg("-i", "embedded.mkv", "-i", "edit.srt", "-i", "invalid.srt",
           "-map", "0", "-map", "1", "-map", "2", "-c", "copy", "mixed.mkv")
    mixed = Path("mixed.mkv")
    mixed.write_bytes(mixed.read_bytes().replace(b"BadUTF8", b"BadUTF\xff"))
