import contextlib
import functools
import os
from pathlib import Path

try:
    import fcntl
except ImportError:  # pragma: no cover - Windows 本地开发没有 fcntl
    fcntl = None  # type: ignore[assignment]

# app/rexhub/config.py → parents[3] = 部署根 server/（server/api/app/rexhub → 上三级）。
# RexHub 自己的 JSON 运行时数据单独放 data/rexhub/，与 next-web 的 data/ 互不干扰。
BASE_DIR = Path(__file__).resolve().parents[3]
DATA_DIR = Path(os.environ.get("REXHUB_DATA_DIR", BASE_DIR / "data" / "rexhub"))

HOST = os.environ.get("REXHUB_HOST", "0.0.0.0")


@contextlib.contextmanager
def advisory_lock(target: Path | str):
    """跨进程排他锁：用于 JSON 状态文件的读-改-写，避免双 API 实例互相覆盖。"""
    if fcntl is None:
        yield
        return
    lock_path = Path(str(target) + ".lock")
    try:
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        fh = open(lock_path, "a+")
    except OSError:
        yield
        return
    try:
        try:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
        except OSError:
            yield
            return
        try:
            yield
        finally:
            fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
    finally:
        fh.close()


def locked(target: Path | str):
    """装饰器：函数执行期间持有 target 对应的跨进程文件锁。"""

    def decorator(fn):
        @functools.wraps(fn)
        def wrapper(*args, **kwargs):
            with advisory_lock(target):
                return fn(*args, **kwargs)

        return wrapper

    return decorator



def ensure_data_dir() -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
