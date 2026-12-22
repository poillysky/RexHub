import os
import tempfile
import time
import unittest
from pathlib import Path

from app.core import rate_limit


class RateLimitTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self._old_db = os.environ.get("SNS_META_DB")
        os.environ["SNS_META_DB"] = str(Path(self._tmp.name) / "meta.db")
        rate_limit.reset()

    def tearDown(self):
        rate_limit.reset()
        if self._old_db is None:
            os.environ.pop("SNS_META_DB", None)
        else:
            os.environ["SNS_META_DB"] = self._old_db
        self._tmp.cleanup()

    def test_limit_and_scope_isolation(self):
        self.assertTrue(rate_limit.allow("t", "k", limit=2, window_s=60))
        self.assertTrue(rate_limit.allow("t", "k", limit=2, window_s=60))
        self.assertFalse(rate_limit.allow("t", "k", limit=2, window_s=60))
        # 不同 key / scope 互不影响
        self.assertTrue(rate_limit.allow("t", "other", limit=1, window_s=60))
        self.assertTrue(rate_limit.allow("other-scope", "k", limit=1, window_s=60))

    def test_window_expires(self):
        self.assertTrue(rate_limit.allow("t", "expire", limit=1, window_s=0.05))
        self.assertFalse(rate_limit.allow("t", "expire", limit=1, window_s=0.05))
        time.sleep(0.08)
        self.assertTrue(rate_limit.allow("t", "expire", limit=1, window_s=0.05))

    def test_hits_shared_across_process_reset(self):
        # 清空进程内状态并重新打开库，模拟另一个 API 实例读取同一份计数
        self.assertTrue(rate_limit.allow("t", "shared", limit=1, window_s=60))
        rate_limit.reset()
        self.assertFalse(rate_limit.allow("t", "shared", limit=1, window_s=60))


if __name__ == "__main__":
    unittest.main()
