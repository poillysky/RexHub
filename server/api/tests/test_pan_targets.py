import unittest

from app.rexhub.pan_targets import _resolve_p115_folder


class PanTargetsTest(unittest.TestCase):
    def setUp(self):
        self.raw = {
            "folder_cid": "0",
            "targets": {
                "search": {"folder_cid": "1", "folder_name": "搜索"},
                "movie": {"folder_cid": "2", "folder_name": "电影"},
                "tv": {"folder_cid": "4", "folder_name": "电视剧"},
                "maker": {"folder_cid": "3", "folder_name": "片商"},
            },
        }
        self.legacy = {
            "folder_cid": "0",
            "targets": {
                "search": {"folder_cid": "1", "folder_name": "搜索"},
                "media": {"folder_cid": "5", "folder_name": "影视"},
                "maker": {"folder_cid": "3", "folder_name": "片商"},
            },
        }

    def test_resolve_by_source(self):
        self.assertEqual(_resolve_p115_folder(self.raw, source="search"), ("1", "搜索"))
        self.assertEqual(_resolve_p115_folder(self.raw, source="movie"), ("2", "电影"))
        self.assertEqual(_resolve_p115_folder(self.raw, source="tv"), ("4", "电视剧"))
        self.assertEqual(_resolve_p115_folder(self.raw, source="maker"), ("3", "片商"))

    def test_explicit_folder_cid_wins(self):
        self.assertEqual(
            _resolve_p115_folder(self.raw, source="maker", folder_cid="9"),
            ("9", ""),
        )

    def test_legacy_media_inherited_by_movie_and_tv(self):
        self.assertEqual(_resolve_p115_folder(self.legacy, source="movie"), ("5", "影视"))
        self.assertEqual(_resolve_p115_folder(self.legacy, source="tv"), ("5", "影视"))
        self.assertEqual(_resolve_p115_folder(self.legacy, source="media"), ("5", "影视"))

    def test_legacy_aliases(self):
        self.assertEqual(_resolve_p115_folder(self.raw, source="fc2"), ("3", "片商"))
        self.assertEqual(_resolve_p115_folder(self.raw, source="warehouse"), ("1", "搜索"))


if __name__ == "__main__":
    unittest.main()
