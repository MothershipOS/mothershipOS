"""A recipe that lists a folder at parse time says so: else a file added there ends the next build ("basehash value changed")"""
import glob
import os
import re
import unittest

LAYER = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../meta-mothership")


class Listed(unittest.TestCase):
    def test_a_listed_folder_is_a_dependency(self):
        seen = 0
        for p in glob.glob(LAYER + "/**/*.*", recursive=True):
            if not p.endswith((".bb", ".bbclass", ".inc", ".bbappend")):
                continue
            with open(p) as f:
                s = f.read()
            # patches put into SRC_URI, and variables set at once (:=): both are evaluated while parsing
            if re.search(r"glob\.glob\(.*\.patch", s) or re.search(r"^\w+ :=.*listdir", s, re.M):
                seen += 1
                self.assertIn("mark_dependency", s, os.path.relpath(p, LAYER))
        self.assertGreaterEqual(seen, 5)


if __name__ == "__main__":
    unittest.main()
