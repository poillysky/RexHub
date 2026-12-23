"""FastAPI app package。"""

import os as _os

# Python 3.12 兼容：p115client 0.0.9.8+ 在模块顶层直接
# `from os import process_cpu_count`，而该函数 3.13 才引入。
# 在任何 app.* 子模块导入前补齐同义实现，避免 import 失败。
if not hasattr(_os, "process_cpu_count"):
    _os.process_cpu_count = _os.cpu_count  # type: ignore[attr-defined]
