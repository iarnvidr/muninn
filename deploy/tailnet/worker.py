"""Offline, single-consumer analysis of Muninn's social archive."""
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
import time

ROOT = Path(os.environ.get("SOCIAL_ROOT","/library"))
MODEL = Path(os.environ.get("WHISPER_MODEL","/model"))
VERSION = 1

SCHEMA = """
CREATE TABLE IF NOT EXISTS analysis (
    post_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, updated REAL NOT NULL,
    transcript TEXT NOT NULL DEFAULT '', speech_state TEXT NOT NULL DEFAULT '',
    ocr TEXT NOT NULL DEFAULT '', ocr_state TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT '', subcategory TEXT NOT NULL DEFAULT '',
    classifier TEXT NOT NULL DEFAULT '', audio TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0, retry_after REAL NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS inbox_import(
    source_id TEXT PRIMARY KEY, post_id TEXT, label TEXT, category TEXT, subcategory TEXT,
    transcript_status TEXT, transcript TEXT, attachments INTEGER);
CREATE INDEX IF NOT EXISTS inbox_post ON inbox_import(post_id);
"""

# Compact domain vocabulary anchors a classifier fitted to the owner's previously
# categorized posts. Neither user tags nor predictions are used as training labels.
TOPICS = {
    "coding":"python javascript debugging github docker kubernetes linux typescript rust developer programming coding software sql nodejs api terminal vscode computer frontend backend database programmer",
    "recipe":"recipe recipes cooking ingredients delicious garlic butter oven chicken baking flour tbsp sauce onion pasta sugar dinner meal opskrift ingredienser madlavning",
    "workout":"workout workouts fitness exercise gym muscle training pushups squat deadlift dumbbell mobility strength stretching reps sets træning",
    "education":"history geography science physics chemistry education learning mathematics facts explained undervisning",
    "travel":"travel flights tourist vacation airline itinerary airport sightseeing hotel destinations backpacking rejse ferie",
    "repair":"repair replace fixing diy plumbing carpentry woodworking drill workshop tools maintenance reparation",
    "parenting":"parenting baby newborn toddler kids children childcare parents forældre børn",
    "shopping":"shopping discount price coupon deals shop sale amazon køb tilbud",
    "comedy":"comedy funny humor joke jokes hilarious comedian parody memes sketch prank",
    "music":"music musician instruments guitar piano drums singer koncert songwriter musik",
    "sports":"football basketball soccer tennis championship tournament athlete match fodbold",
    "news":"election news politics government president parliament breaking nyheder",
    "lifestyle":"lifestyle skincare fashion makeup decor beauty outfit routine bolig"
}
STOP = set("the you and your this that with what for how from like can have are out all get one about just but not they more them then when into going will want make need was were why these which right also here hvis ikke det der med som til den jeg for har skal kan and instagram reels tiktok video videos viral fyp follow link bio share".split())


def tokens(text):
    return [t for t in re.findall(r"[^\W_]{3,30}",text.lower()) if t not in STOP and not t.isdigit()]


class Classifier:
    def __init__(self,db):
        documents = db.execute("""SELECT p.caption,p.transcript,i.category
            FROM posts p JOIN inbox_import i ON p.id=i.post_id
            WHERE i.category NOT IN ('','other','unclassified','rejected') GROUP BY p.id""").fetchall()
        counts, freq, sizes = defaultdict(Counter), Counter(), Counter()
        for caption, transcript, category in documents:
            words = set(tokens(caption+" "+transcript))
            counts[category].update(words)
            freq.update(words)
            sizes[category] += 1
        self.weights = defaultdict(dict)
        for category, group in counts.items():
            for word,n in group.items():
                if n < 3:
                    continue
                lift = (n+1)*(len(documents)+1)/((freq[word]+2)*(sizes[category]+2))
                if lift > 1.65:
                    self.weights[word][category] = min(2,math.log(lift))*n/(n+5)
        for category, words in TOPICS.items():
            for word in words.split():
                self.weights[word][category] = 2.4

    def classify(self,caption,transcript,ocr):
        scores = Counter()
        seen = set()
        for text, weight in ((caption,1.3),(transcript,1),(ocr,0.9)):
            current = set(tokens(text))-seen
            for word in sorted(current):
                for topic, amount in self.weights.get(word,{}).items():
                    scores[topic] += amount*weight
            seen.update(current)
        best = scores.most_common(2)
        if not best or best[0][1] < 2 or (len(best)>1 and best[0][1]<best[1][1]*1.15):
            return "unclassified"
        return best[0][0]


def run(*args,timeout=60):
    return subprocess.run(args,capture_output=True,timeout=timeout,check=True).stdout


def ffmpeg(file,*args):
    return run("ffmpeg","-v","error","-nostdin","-protocol_whitelist","file","-threads","2",
               "-i",str(file),"-threads","1",*args,timeout=150)


@lru_cache(maxsize=1)
def model():
    from faster_whisper import WhisperModel
    return WhisperModel(str(MODEL),device="cpu",compute_type="int8",cpu_threads=3,
                        num_workers=1,local_files_only=True)


def speech(file):
    if file is None:
        return "","no_audio"
    probe = run("ffprobe","-v","error","-protocol_whitelist","file","-select_streams","a:0",
                "-show_entries","stream=index","-of","csv=p=0",str(file),timeout=15)
    if not probe.strip():
        return "","no_audio"
    with tempfile.TemporaryDirectory() as tmp:
        import numpy as np
        pcm = str(Path(tmp)/"source.s16le")
        ffmpeg(file,"-map","0:a:0","-vn","-ac","1","-ar","16000","-f","s16le",pcm)
        samples = np.fromfile(pcm,dtype="<i2").astype(np.float32)/32768.0
        segments,_ = model().transcribe(samples,beam_size=2,vad_filter=True,condition_on_previous_text=False)
        parts = []
        for segment in segments:
            if not math.isfinite(segment.avg_logprob) or re.search(r"(.)\1{24,}",segment.text):
                raise ValueError("Invalid transcription")
            if segment.text.strip():
                parts.append(segment.text.strip())
        text = " ".join(parts)
        return text[:80000], "done" if text else "no_speech"


def frames(file):
    if file.suffix != ".mp4":
        yield ffmpeg(file,"-vf","scale=1100:-2","-frames:v","1","-f","image2pipe","-c:v","png","-")
        return
    duration = float(run("ffprobe","-v","error","-protocol_whitelist","file",
                         "-show_entries","format=duration","-of","csv=p=0",str(file)))
    for fraction in ([.12,.5,.82] if duration>=6 else [.4]):
        image = run("ffmpeg","-v","error","-nostdin","-protocol_whitelist","file","-threads","2",
                    "-ss",str(duration*fraction),"-i",str(file),"-vf","scale=960:-2",
                    "-frames:v","1","-threads","1","-f","image2pipe","-c:v","png","-")
        if image:
            yield image


def image_lines(image):
    output = subprocess.run(["tesseract","stdin","stdout","-l","eng+dan","--psm","11","tsv"],
        input=image,capture_output=True,check=True,timeout=45).stdout.decode(errors="replace")
    lines = defaultdict(list)
    for record in output.splitlines()[1:]:
        cols = record.split("\t",11)
        if len(cols)==12 and cols[0]=="5" and float(cols[10])>=55:
            lines[tuple(cols[1:5])].append(cols[11])
    return [" ".join(words).strip() for words in lines.values()]


def ocr(files):
    result, unique = [], set()
    # Match the worker's three CPU allocation and retain slide order.
    with ThreadPoolExecutor(max_workers=3) as pool:
        images = (frame for file in files for frame in frames(file))
        for lines in pool.map(image_lines,images):
            for line in lines:
                folded = line.casefold()
                if len(re.sub(r"\W","",line))>=3 and folded not in unique:
                    unique.add(folded)
                    result.append(line)
    text = "\n".join(result)[:32000]
    return text, "done" if text else "no_text"


def assets(root,row):
    ident = row["id"]
    if not re.fullmatch(r"[a-f0-9]{32}",ident):
        raise ValueError()
    folder = root/ident
    names = json.loads(row["files"])
    audio = next((name for name in ("998.m4a","998.mp3") if (folder/name).is_file()),"")
    files = []
    digest = hashlib.sha256(str(VERSION).encode())
    for name in names+([audio] if audio else []):
        path = folder/name
        if not re.fullmatch(r"\d{1,5}\.(?:mp4|png|jpg|webp|m4a|mp3)",name) or path.resolve()!=path:
            raise ValueError()
        stat = path.stat()
        digest.update(f"{name}:{stat.st_size}:{stat.st_mtime_ns}".encode())
        files.append(path)
    if audio:
        files.pop()
    return files,audio,digest.hexdigest()


def process(db,root,classifier,row,files,audio,stamp):
    ident = row["id"]
    previous = db.execute("SELECT * FROM analysis WHERE post_id=? AND fingerprint=?",(ident,stamp)).fetchone()
    imported = db.execute("""SELECT * FROM inbox_import WHERE post_id=? ORDER BY
        (category NOT IN ('','unclassified')) DESC,length(transcript) DESC LIMIT 1""",(ident,)).fetchone()
    transcript, speech_state = row["transcript"],"imported"
    recognized, ocr_state = "",""
    if previous:
        transcript,speech_state = previous["transcript"],previous["speech_state"]
        recognized,ocr_state = previous["ocr"],previous["ocr_state"]
    if not transcript and imported and imported["transcript_status"] in ("no_audio","no_speech") and not audio:
        speech_state = imported["transcript_status"]
    elif not transcript and speech_state not in ("no_audio","no_speech"):
        try:
            sound = root/ident/audio if audio else next((p for p in files if p.suffix==".mp4"),None)
            transcript,speech_state = speech(sound)
        except Exception as e:
            print("Speech failed",type(e).__name__)
            speech_state = "failed"
    if ocr_state not in ("done","no_text"):
        try:
            recognized,ocr_state = ocr(files)
        except Exception as e:
            print("OCR failed",type(e).__name__)
            ocr_state = "failed"
    category = imported["category"] if imported else ""
    sub = imported["subcategory"] if imported else ""
    source = "imported"
    if category in ("","unclassified"):
        category = classifier.classify(row["caption"],transcript,recognized)
        source = "local"
    attempts = previous["attempts"]+1 if previous else 1
    retry = 0
    if "failed" in (speech_state,ocr_state):
        retry = time.time() + min(21600,60*2**min(attempts,8))
    # Never keep a database transaction open during media processing.
    with db:
        db.execute("""INSERT OR REPLACE INTO analysis(post_id,fingerprint,updated,transcript,speech_state,
            ocr,ocr_state,category,subcategory,classifier,audio,attempts,retry_after)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)""",
            (ident,stamp,time.time(),transcript,speech_state,recognized,ocr_state,
             category,sub,source,audio,attempts,retry))


def seed_imports(db):
    # Make the original categories and slideshow controls available during backfill.
    with db:
        db.execute("""INSERT OR IGNORE INTO analysis(post_id,fingerprint,updated,category,
            subcategory,classifier,speech_state)
            SELECT post_id,'queued',0,category,subcategory,'imported',transcript_status
            FROM inbox_import ORDER BY (category NOT IN ('','unclassified')) DESC""")
        for name in ("998.mp3","998.m4a"):
            db.executemany("UPDATE analysis SET audio=? WHERE post_id=? AND audio=''",
                [(name,p.parent.name) for p in ROOT.glob("*/"+name)])


def main():
    while not (ROOT/"catalog.sqlite").exists():
        time.sleep(3)
    db = sqlite3.connect(ROOT/"catalog.sqlite",timeout=30)
    db.row_factory = sqlite3.Row
    db.executescript(SCHEMA)
    seed_imports(db)
    classifier = Classifier(db)
    print("Analysis ready")
    done = 0
    while True:
        work = 0
        # New saves and carousels take precedence over video backfill.
        rows = db.execute("""SELECT p.id,p.files,p.caption,p.transcript,a.fingerprint,a.retry_after
            FROM posts p LEFT JOIN analysis a ON p.id=a.post_id
            WHERE p.state='ready' AND p.files!='[]'
            ORDER BY NOT EXISTS(SELECT 1 FROM inbox_import WHERE post_id=p.id) DESC,
                (a.post_id IS NULL OR a.speech_state='') DESC,
                p.files NOT LIKE '%.mp4%' DESC,p.created DESC""").fetchall()
        for row in rows:
            try:
                files,audio,stamp = assets(ROOT,row)
                if stamp==row["fingerprint"] and (not row["retry_after"] or row["retry_after"]>time.time()):
                    continue
                process(db,ROOT,classifier,row,files,audio,stamp)
                work += 1
                done += 1
                if done%25==0:
                    print("Processed",done)
                if work>=4:
                    break
            except Exception as e:
                print("Post unavailable",type(e).__name__)
        if not work:
            time.sleep(10)


if __name__=="__main__":
    main()
