"""Creative Desk's local speech recognition and deterministic video renderer."""
import argparse
import base64
import math
import os
import re
import json
import random
import subprocess
import textwrap
import wave
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, Request, build_opener

from PIL import Image, ImageDraw, ImageFont

WIDTH, HEIGHT, FPS = 720, 1280, 30
INK = "#111d37"
CREAM = "#fff4dc"
AMBER = "#ffc86c"
COLORS = dict(ink=INK, cream=CREAM, amber=AMBER, mint="#7ef0d7", coral="#ef775c",
              blue="#5784b7", purple="#9e8cd5", white="#e1f6f3", brown="#ad6a4d", pink="#dc9fa4")
WORLDS = {
    "night": ("#111d3b", "#37486f", "#283959", "#192945", "#15213a"),
    "dusk": ("#1a254f", "#655888", "#44406f", "#312e53", "#212440"),
    "day": ("#9ee1ce", "#639eaa", "#659991", "#427d74", "#355d63"),
}
FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"


def ffmpeg(*args):
    subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y", *args], check=True)


def narration_seconds():
    with wave.open("narration.wav") as audio:
        return audio.getnframes() / audio.getframerate()


def transcribe(mock):
    ffmpeg("-protocol_whitelist", "file", "-format_whitelist",
           "mp3,wav,mov,aac,ogg,flac,matroska,webm,aiff",
           "-i", "voiceover", "-map", "0:a:0", "-map_metadata", "-1",
           "-threads", "1", "-ac", "1", "-ar", "24000", "-t", "181", "narration.wav")
    duration = narration_seconds()
    if duration < 1 or duration > 180:
        raise ValueError("Choose a recording between one second and three minutes.")
    if mock:
        cues = [{"start": 0, "end": min(duration, 4), "text": "This is a Creative Desk video test."}]
    else:
        from faster_whisper import WhisperModel
        import numpy as np

        pcm = subprocess.check_output([
            "ffmpeg", "-nostdin", "-loglevel", "error", "-i", "narration.wav",
            "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1",
        ], timeout=30)
        speech = np.frombuffer(pcm, dtype="<i2").astype(np.float32) / 32768
        model = WhisperModel(str(Path(__file__).resolve().parent / "speech-model"),
                             device="cpu", compute_type="int8", cpu_threads=1, local_files_only=True)
        segments, _ = model.transcribe(speech, word_timestamps=True, vad_filter=True, beam_size=2)
        cues = []
        for segment in segments:
            words = []
            for word in segment.words or []:
                if words and (len(words) >= 9 or word.end - words[0].start > 3.5):
                    add_cue(cues, words, duration)
                    words = []
                words.append(word)
            add_cue(cues, words, duration)
    if not cues:
        raise ValueError("No speech detected.")
    Path("transcript.json").write_text(json.dumps(cues, ensure_ascii=False))


def speech_cues(alignment, duration):
    chars = alignment["characters"]
    starts = alignment["character_start_times_seconds"]
    ends = alignment["character_end_times_seconds"]
    if not (len(chars) == len(starts) == len(ends)) or any(
        not isinstance(c, str) or len(c) != 1 for c in chars
    ):
        raise ValueError("Invalid ElevenLabs speech alignment.")
    prior = 0
    for start, end in zip(starts, ends):
        if not math.isfinite(start) or not math.isfinite(end) or start < prior or end < start:
            raise ValueError("Invalid ElevenLabs speech timing.")
        prior = start
    from types import SimpleNamespace

    cues, words = [], []
    for match in re.finditer(r"\S+", "".join(chars)):
        start, end = starts[match.start()], ends[match.end() - 1]
        if words and (len(words) >= 8 or end - words[0].start > 3.5):
            add_cue(cues, words, duration)
            words = []
        words.append(SimpleNamespace(word=" " + match.group(), start=start, end=end))
    add_cue(cues, words, duration)
    if not cues:
        raise ValueError("ElevenLabs returned no usable speech timing.")
    return cues


class DirectRequest(HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        return None


def synthesize(mock):
    output = Path("transcript.json")
    if output.is_file() and Path("narration.wav").is_file():
        return
    text = json.loads(Path("project.json").read_text())["script"]
    cached = Path("speech-response.json")
    if mock:
        ffmpeg("-f", "lavfi", "-i", "anullsrc=r=24000:cl=mono", "-t", "5", "narration.wav")
        cues = [{"start": 0, "end": 5, "text": " ".join(text.split())[:160]}]
    else:
        if not cached.is_file():
            config = json.loads(Path(os.environ["POCKET_SPEECH_CONFIG"]).read_text())
            voice = config["voice_id"]
            if not re.fullmatch(r"[A-Za-z0-9_-]{1,100}", voice):
                raise ValueError("Invalid ElevenLabs voice ID.")
            url = f"https://api.elevenlabs.io/v1/text-to-speech/{voice}/with-timestamps?output_format=mp3_44100_128"
            request = Request(url, data=json.dumps({"text": text, "model_id": "eleven_multilingual_v2"}).encode(),
                              headers={"xi-api-key": config["api_key"], "Content-Type": "application/json"})
            del config
            try:
                with build_opener(DirectRequest()).open(request, timeout=75) as response:
                    raw = response.read(12 * 1024 * 1024 + 1)
            except HTTPError as error:
                raise ValueError(f"ElevenLabs returned HTTP {error.code}.") from None
            if len(raw) > 12 * 1024 * 1024:
                raise ValueError("ElevenLabs response exceeded the voiceover size limit.")
            tmp = cached.with_suffix(".tmp")
            tmp.write_bytes(raw)
            tmp.replace(cached)
        result = json.loads(cached.read_bytes())
        Path("voiceover").write_bytes(base64.b64decode(result["audio_base64"], validate=True))
        ffmpeg("-f", "mp3", "-i", "voiceover", "-map", "0:a:0", "-ac", "1", "-ar", "24000",
               "-threads", "1", "-t", "181", "narration.wav")
        duration = narration_seconds()
        if not 0 < duration <= 180:
            raise ValueError("Shorten your script so the narration fits in three minutes.")
        cues = speech_cues(result.get("alignment") or result["normalized_alignment"], duration)
    tmp = output.with_suffix(".tmp")
    tmp.write_text(json.dumps(cues, ensure_ascii=False))
    tmp.replace(output)
    cached.unlink(missing_ok=True)


def add_cue(cues, words, duration):
    if not words:
        return
    text = "".join(word.word for word in words).strip()
    start = max(0, words[0].start, cues[-1]["end"] if cues else 0)
    end = min(duration, words[-1].end)
    if text and end > start:
        cues.append({"start": round(start, 3), "end": round(end, 3), "text": text[:160]})


def mix(color_a, color_b, amount):
    def rgb(color):
        return tuple(int(color[index:index + 2], 16) for index in (1, 3, 5))
    return tuple(round(a + (b - a) * amount) for a, b in zip(rgb(color_a), rgb(color_b)))


def backdrop(world):
    sky, horizon, distant, nearby, floor = WORLDS[world]
    canvas = Image.new("RGB", (WIDTH, HEIGHT))
    draw = ImageDraw.Draw(canvas)
    for y in range(HEIGHT):
        draw.line((0, y, WIDTH, y), fill=mix(sky, horizon, min(y / 920, 1)))
    rng = random.Random(34)
    if world != "day":
        for _ in range(76):
            x, y = rng.randrange(WIDTH), rng.randrange(30, 800)
            shade = rng.choice(["#52648b", "#7c8fb4", "#c8d3e7"])
            draw.ellipse((x, y, x + 2, y + 2), fill=shade)
    draw.ellipse((470, 341, 581, 452), fill="#eccf9b")
    if world == "day":
        draw.polygon([(0, 867), (161, 579), (245, 669), (369, 492), (487, 667), (612, 580), (720, 720), (720, 1070), (0, 1070)], fill=distant)
        draw.polygon([(0, 888), (118, 827), (259, 856), (510, 746), (720, 829), (720, 1100), (0, 1100)], fill=nearby)
    else:
        for color, baseline in [(distant, 1000), (nearby, 1060)]:
            x = -10
            while x < WIDTH:
                w, top = rng.randrange(42, 88), rng.randrange(608, 907)
                draw.rectangle((x, top, x + w, baseline), fill=color)
                for wx in range(x + 9, x + w - 4, 17):
                    for wy in range(top + 15, baseline - 10, 27):
                        if rng.random() < .45:
                            draw.rounded_rectangle((wx, wy, wx + 7, wy + 11), 2, fill="#b79a69")
                x += w + rng.randrange(8, 17)
    draw.rectangle((0, 1049, WIDTH, HEIGHT), fill=floor)
    draw.line((0, 1050, WIDTH, 1050), fill=nearby, width=5)
    return canvas


def illustration(scene_image, art):
    layer = Image.new("RGBA", scene_image.size)
    draw = ImageDraw.Draw(layer)
    for item in art:
        kind = item["kind"]
        fill = COLORS[item["color"]]
        x, y, w, h = (max(0, min(400, int(item[k]))) for k in ("x", "y", "w", "h"))
        xy = (round(84 + 1.38 * x), round(381 + 1.38 * y))
        if kind == "line":
            draw.line((*xy, round(84 + 1.38 * w), round(381 + 1.38 * h)), fill=fill, width=6)
            continue
        box = (*xy, xy[0] + round(1.38 * w), xy[1] + round(1.38 * h))
        if kind == "rect":
            draw.rectangle(box, fill=fill)
        elif kind == "round":
            draw.rounded_rectangle(box, radius=max(3, min(w, h) // 4), fill=fill)
        elif kind == "oval":
            draw.ellipse(box, fill=fill)
        elif kind == "triangle":
            draw.polygon([((box[0] + box[2]) // 2, box[1]), (box[2], box[3]), (box[0], box[3])], fill=fill)
        else:
            raise ValueError("Unsupported art shape.")
    return layer


def title_card(image, headline, accent):
    lines = [(headline.upper(), CREAM)]
    if accent.strip():
        lines.append((accent.upper(), AMBER))
    draw = ImageDraw.Draw(image)
    size = 58
    font = ImageFont.truetype(FONT, size)
    while max(font.getlength(line) for line, _ in lines) > WIDTH - 128 and size > 28:
        size -= 1
        font = ImageFont.truetype(FONT, size)
    width = max(font.getlength(line) for line, _ in lines) + 58
    bottom = 169 + (size + 7) * len(lines) + 42
    draw.rounded_rectangle((360 - width / 2, 175, 360 + width / 2, bottom + 7), radius=20, fill="#0e172b")
    draw.rounded_rectangle((360 - width / 2, 169, 360 + width / 2, bottom), radius=20, fill=INK, outline="#d77e73", width=2)
    for i, (line, color) in enumerate(lines):
        draw.text((360, 190 + (size + 7) * i), line, font=font, fill=color, anchor="mt")


def ass_time(seconds):
    centis = round(seconds * 100)
    return f"{centis // 360000}:{centis // 6000 % 60:02}:{centis // 100 % 60:02}.{centis % 100:02}"


def captions(cues):
    lines = [
        "[Script Info]", "ScriptType: v4.00+", "PlayResX: 720", "PlayResY: 1280", "[V4+ Styles]",
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding",
        "Style: Narration,DejaVu Sans,35,&H00DCF4FF,&H00DCF4FF,&H00371D11,&H00371D11,-1,0,0,0,100,100,0,0,3,8,0,2,90,90,257,1",
        "[Events]", "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    ]
    for cue in cues:
        safe = cue["text"].translate(str.maketrans({"\\": "＼", "{": "｛", "}": "｝"}))
        wrapped = r"\N".join(textwrap.wrap(safe, width=31))
        lines.append(f"Dialogue: 0,{ass_time(cue['start'])},{ass_time(cue['end'])},Narration,,0,0,0,,{wrapped}")
    Path("captions.ass").write_text("\n".join(lines) + "\n")


def render():
    cues = json.loads(Path("approved.json").read_text())
    scenes = json.loads(Path("storyboard.json").read_text())["scenes"]
    if not 1 <= len(scenes) <= 16 or scenes[0]["cue"] != 0:
        raise ValueError("Storyboard must start at the first caption and have up to 16 scenes.")
    prior = -1
    starts = []
    total = round(narration_seconds() * FPS)
    for scene in scenes:
        index = scene["cue"]
        if type(index) is not int or not prior < index < len(cues):
            raise ValueError("Storyboard cue order is invalid.")
        if not 1 <= len(scene["art"]) <= 40 or not scene["headline"].strip():
            raise ValueError("Storyboard needs a headline and illustrated subject for each scene.")
        starts.append(0 if index == 0 else round(cues[index]["start"] * FPS))
        prior = index
    starts.append(total)
    captions(cues)
    clips = []
    for i, scene in enumerate(scenes):
        frames = starts[i + 1] - starts[i]
        if frames <= 0:
            raise ValueError("Storyboard has an empty scene.")
        image = backdrop(scene["world"])
        title_card(image, scene["headline"][:34], scene["accent"][:34])
        image.save("background.png")
        illustration(image, scene["art"]).save("art.png")
        name = f"beat-{i}.mp4"
        # The text plate stays still while the subject rises into position and floats.
        overlay = "[0:v][1:v]overlay=x=0:y='max(0,42*(1-t*5))+6*sin(t*2)':format=auto,format=yuv420p"
        ffmpeg("-filter_complex_threads", "1", "-loop", "1", "-framerate", str(FPS), "-i", "background.png",
               "-loop", "1", "-framerate", str(FPS), "-i", "art.png", "-filter_complex", overlay,
               "-frames:v", str(frames), "-an", "-threads", "1", "-c:v", "libx264", "-preset", "ultrafast", name)
        clips.append(name)
    Path("clips.txt").write_text("".join(f"file {name}\n" for name in clips))
    ffmpeg("-f", "concat", "-safe", "1", "-i", "clips.txt", "-i", "narration.wav",
           "-map", "0:v:0", "-map", "1:a:0", "-filter_threads", "1", "-vf", "ass=captions.ass",
           "-c:v", "libx264", "-preset", "ultrafast", "-crf", "20", "-threads", "1",
           "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", "-shortest", "export.mp4")
    Path("export.mp4").replace("video.mp4")
    for name in [*clips, "clips.txt", "background.png", "art.png", "captions.ass"]:
        Path(name).unlink(missing_ok=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("stage", choices=("transcribe", "synthesize", "render"))
    parser.add_argument("--mock", action="store_true")
    args = parser.parse_args()
    if args.stage == "transcribe":
        transcribe(args.mock)
    elif args.stage == "synthesize":
        synthesize(args.mock)
    else:
        render()
