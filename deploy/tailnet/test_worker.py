"""Run in the analysis image. All fixtures are local and synthetic."""
import sqlite3
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch

import worker as w


class Analysis(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.db = sqlite3.connect(":memory:")
        self.db.row_factory = sqlite3.Row
        self.db.executescript("""
            CREATE TABLE posts(id,caption,transcript);
        """ + w.SCHEMA)
        self.classifier = w.Classifier(self.db)
        self.row = dict(id="1"*32,files='["0.jpg"]',caption="",transcript="")
        folder = self.root/self.row["id"]
        folder.mkdir()
        (folder/"0.jpg").write_bytes(b"fixture")
        self.folder = folder

    def tearDown(self):
        self.db.close()
        self.temp.cleanup()

    def process(self):
        w.process(self.db,self.root,self.classifier,self.row,*w.assets(self.root,self.row))
        return self.db.execute("SELECT * FROM analysis").fetchone()

    def test_keywords_and_ambiguous(self):
        for text,category in [("Python debugger Docker API","coding"),("butter onion garlic","recipe"),
                              ("squat glutes workout","workout"),("","unclassified")]:
            self.assertEqual(self.classifier.classify("",text,""),category)

    def test_preserve_old_labels_and_transcript(self):
        self.row["transcript"] = "Already transcribed"
        self.db.execute("INSERT INTO inbox_import VALUES('a',?,'liked','workout','legs','done','',1)",
                        (self.row["id"],))
        with patch.object(w,"speech") as stt, patch.object(w,"ocr",return_value=("recipe ingredients","done")):
            item = self.process()
            stt.assert_not_called()
        self.assertEqual(item["category"],"workout")
        self.assertEqual(item["subcategory"],"legs")
        self.assertEqual(item["transcript"],"Already transcribed")
        self.assertEqual(item["ocr"],"recipe ingredients")

    def test_slideshow_audio_and_retry(self):
        (self.folder/"998.mp3").write_bytes(b"fixture")
        with patch.object(w,"speech",return_value=("talking about python","done")) as stt:
            with patch.object(w,"ocr",side_effect=TimeoutError()):
                self.assertGreater(self.process()["retry_after"],0)
            with patch.object(w,"ocr",return_value=("Docker","done")):
                item = self.process()
            stt.assert_called_once_with(self.folder/"998.mp3")
            self.assertEqual(item["category"],"coding")
            self.assertEqual(item["retry_after"],0)
            self.assertEqual(item["audio"],"998.mp3")

    def test_file_boundaries_and_invalidation(self):
        fingerprint = w.assets(self.root,self.row)[2]
        (self.folder/"0.jpg").write_bytes(b"different")
        self.assertNotEqual(w.assets(self.root,self.row)[2],fingerprint)
        self.row["files"]='["../0.jpg"]'
        with self.assertRaises(ValueError):
            w.assets(self.root,self.row)


if __name__ == "__main__":
    unittest.main()
