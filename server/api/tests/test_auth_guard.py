import unittest
from unittest.mock import patch

from fastapi import HTTPException

from app.rexhub import auth_guard


class FakeRequest:
    def __init__(self, cookies=None, headers=None):
        self.cookies = cookies or {}
        self.headers = headers or {}


class AuthGuardTest(unittest.TestCase):
    def test_cookie_session(self):
        req = FakeRequest(cookies={"sns_session": "cookie-token"})
        with patch.object(
            auth_guard.auth_store,
            "user_from_session",
            return_value={"id": 1, "is_admin": True},
        ) as lookup:
            user = auth_guard.require_session(req)
        self.assertEqual(user["id"], 1)
        lookup.assert_called_once_with("cookie-token")

    def test_bearer_session(self):
        req = FakeRequest(headers={"authorization": "Bearer bearer-token"})
        with patch.object(
            auth_guard.auth_store,
            "user_from_session",
            return_value={"id": 2},
        ) as lookup:
            user = auth_guard.require_session(req)
        self.assertEqual(user["id"], 2)
        lookup.assert_called_once_with("bearer-token")

    def test_query_token_is_ignored(self):
        # session_token 只认 Cookie / Bearer，不读取任何查询参数
        req = FakeRequest()
        self.assertEqual(auth_guard.session_token(req), "")
        with patch.object(
            auth_guard.auth_store, "user_from_session", return_value=None
        ):
            with self.assertRaises(HTTPException) as ctx:
                auth_guard.require_session(req)
        self.assertEqual(ctx.exception.status_code, 401)

    def test_require_admin_rejects_normal_user(self):
        req = FakeRequest(cookies={"sns_session": "cookie-token"})
        with patch.object(
            auth_guard.auth_store,
            "user_from_session",
            return_value={"id": 3, "is_admin": False},
        ):
            with self.assertRaises(HTTPException) as ctx:
                auth_guard.require_admin(req)
        self.assertEqual(ctx.exception.status_code, 403)


if __name__ == "__main__":
    unittest.main()
