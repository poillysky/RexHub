import unittest
from unittest.mock import patch

from app.rexhub.routers import drama_hub


class DramaHubCardsTest(unittest.TestCase):
    def test_site_cards_order_and_filter_disabled(self):
        sources = [
            {
                "id": "baidu",
                "name": "百度",
                "tier": "serious",
                "description": "desc-baidu",
                "enabled": True,
            },
            {
                "id": "hongguo",
                "name": "红果",
                "tier": "serious",
                "description": "desc-hongguo",
                "enabled": True,
            },
            {
                "id": "huangguoai",
                "name": "黄果 AI",
                "tier": "private",
                "description": "desc-huangguoai",
                "enabled": True,
            },
            {
                "id": "yeguo",
                "name": "野果",
                "tier": "private",
                "description": "desc-yeguo",
                "enabled": False,
            },
        ]
        row = {"id": "drama-hub", "api_base": "http://x"}
        with patch.object(drama_hub, "_base_of", return_value="http://x"), patch.object(
            drama_hub, "_sources_of", return_value=sources
        ):
            cards = drama_hub.site_cards(row)
        self.assertEqual([card["id"] for card in cards], ["hongguo", "huangguoai", "baidu"])
        self.assertEqual(
            cards[0]["ui"]["shortdrama"]["subtitle"], "desc-hongguo"
        )
        logo = cards[0]["ui"]["shortdrama"]["logo"]
        self.assertIn("/api/services/drama-hub/media?path=", logo)
        self.assertTrue(logo.endswith("%2Fbrand%2Fdrama%2Fhongguo.png"))

    def test_parse_filters(self):
        params = {
            "f_theme": "悬疑",
            "f_theme@0": "悬疑",
            "f_region@1": "内地",
            "tid": "x",
        }
        self.assertEqual(
            drama_hub.parse_filters(params),
            {"theme": "悬疑", "region": "内地"},
        )


if __name__ == "__main__":
    unittest.main()
