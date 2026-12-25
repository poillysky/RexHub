import unittest
from unittest.mock import patch

from fastapi import HTTPException

from app.rexhub.routers import drama_hub, shortdrama


class StreamTokenTest(unittest.TestCase):
    def test_sign_and_verify(self):
        token = shortdrama.sign_stream_token(12)
        self.assertEqual(shortdrama.verify_stream_token(token), "12")
        self.assertIsNone(shortdrama.verify_stream_token(token + "x"))
        self.assertIsNone(shortdrama.verify_stream_token("bad.token"))
        self.assertIsNone(shortdrama.verify_stream_token(""))

    def test_validate_sub_same_origin_api_only(self):
        ctx = drama_hub.HubSite(
            service_id="svc", base="http://drama:8787", source={}
        )
        ok = drama_hub._validate_sub(ctx, "http://drama:8787/api/media/a.ts")
        self.assertEqual(ok, "http://drama:8787/api/media/a.ts")
        with self.assertRaises(HTTPException) as ctx_err:
            drama_hub._validate_sub(ctx, "http://evil:8787/api/a.ts")
        self.assertEqual(ctx_err.exception.status_code, 400)
        with self.assertRaises(HTTPException) as ctx_err2:
            drama_hub._validate_sub(ctx, "http://drama:8787/secret")
        self.assertEqual(ctx_err2.exception.status_code, 400)

    def test_hls_vod_normalization(self):
        raw = b"#EXTM3U\n#EXTINF:1.0,\nseg0.ts\n#EXT-X-ENDLIST\n"
        out = drama_hub.hls_with_vod_type(raw, str(len(raw)))
        self.assertIsNotNone(out)
        self.assertIn(b"#EXT-X-PLAYLIST-TYPE:VOD", out)
        already = b"#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:1.0,\nseg.ts\n#EXT-X-ENDLIST\n"
        self.assertIsNone(drama_hub.hls_with_vod_type(already, str(len(already))))

    def test_hls_target_suffix(self):
        self.assertTrue(drama_hub._is_hls_target("http://x/a/index.m3u8?t=1"))
        self.assertTrue(drama_hub._is_hls_target("http://x/list.M3U"))
        self.assertFalse(drama_hub._is_hls_target("http://x/a/seg.ts"))

    def test_legacy_route_id_lookup_strips_prefix(self):
        def get_service(sid):
            if sid in {"leg", "exact"}:
                return {"id": sid, "source_kind": "shortdrama"}
            return None

        with patch.object(shortdrama.services_store, "get_service", side_effect=get_service):
            self.assertEqual(shortdrama._service_for_site("legacy:leg")["id"], "leg")
            self.assertEqual(shortdrama._service_for_site("exact")["id"], "exact")
            self.assertIsNone(shortdrama._service_for_site("legacy:missing"))


if __name__ == "__main__":
    unittest.main()
