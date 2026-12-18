"""Parwaz Tier 1 provider aliases (research/02-providers.md §5.1).

Every new hosted vendor must resolve to the OpenAI-compatible adapter, with
its own base URL and its own key env var(s) — never the generic
openai-compatible key. Expected values below are copied from the research
report; if a provider moves, update the report/catalog and this table
together.

Written as unittest so it runs with the stdlib runner as well as pytest:
    PYTHONPATH=src python3 -m unittest tests.test_parwaz_providers
(httpx, a brain dependency, must be installed for get_provider imports.)
Only fake key values are used.
"""

from __future__ import annotations

import os
import unittest
from unittest import mock

from freefall.config import DEFAULT_BASE_URLS, DEFAULT_KEY_ENVS, Config
from freefall.providers import VENDORS, get_provider
from freefall.providers.openai_compatible import OpenAICompatibleProvider

# vendor -> (base URL, [key env vars in order]) — research §5.1, verbatim.
TIER1 = {
    "groq": ("https://api.groq.com/openai/v1", ["GROQ_API_KEY"]),
    "cerebras": ("https://api.cerebras.ai/v1", ["CEREBRAS_API_KEY"]),
    "mistral": ("https://api.mistral.ai/v1", ["MISTRAL_API_KEY"]),
    "nvidia": ("https://integrate.api.nvidia.com/v1", ["NVIDIA_API_KEY", "NVIDIA_NIM_API_KEY"]),
    "sambanova": ("https://api.sambanova.ai/v1", ["SAMBANOVA_API_KEY"]),
    "cloudflare": (
        "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1",
        ["CLOUDFLARE_API_TOKEN", "CLOUDFLARE_API_KEY"],
    ),
    "ovh": ("https://oai.endpoints.kepler.ai.cloud.ovh.net/v1", ["OVH_AI_ENDPOINTS_ACCESS_TOKEN"]),
    "dashscope": ("https://dashscope-intl.aliyuncs.com/compatible-mode/v1", ["DASHSCOPE_API_KEY"]),
    "qwen": ("https://dashscope-intl.aliyuncs.com/compatible-mode/v1", ["DASHSCOPE_API_KEY"]),
    "together": ("https://api.together.ai/v1", ["TOGETHER_API_KEY"]),
    "huggingface": ("https://router.huggingface.co/v1", ["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"]),
    "hf": ("https://router.huggingface.co/v1", ["HF_TOKEN", "HUGGING_FACE_HUB_TOKEN"]),
}

ALL_KEY_ENVS = sorted({env for _, envs in TIER1.values() for env in envs})


def clean_env(**overrides: str) -> dict[str, str]:
    """Environment with every Tier 1 key/base-url override removed, plus
    the caller's fake values. Keeps the test independent of the host."""
    env = dict(os.environ)
    for name in ALL_KEY_ENVS:
        env.pop(name, None)
    env.pop("CLOUDFLARE_ACCOUNT_ID", None)
    for vendor in TIER1:
        env.pop(f"FREEFALL_{vendor.upper().replace('-', '_')}_BASE_URL", None)
    env.update(overrides)
    return env


class TestTier1Vendors(unittest.TestCase):
    def test_every_tier1_vendor_is_an_openai_compatible_alias(self):
        for vendor in TIER1:
            with self.subTest(vendor=vendor):
                self.assertEqual(VENDORS.get(vendor), "openai_compatible")

    def test_no_github_models_alias(self):
        # GitHub Models was retired 2026-07-30; never offer it (research §3.5).
        self.assertNotIn("github", VENDORS)
        self.assertNotIn("github-models", VENDORS)

    def test_base_urls_and_key_envs_match_research(self):
        cfg = Config()
        for vendor, (url, envs) in TIER1.items():
            with self.subTest(vendor=vendor):
                self.assertEqual(DEFAULT_BASE_URLS.get(vendor), url)
                self.assertEqual(DEFAULT_KEY_ENVS.get(vendor), envs)
                # Cloudflare's URL is a template: {account_id} is substituted
                # from CLOUDFLARE_ACCOUNT_ID by Config.base_url.
                env = clean_env(CLOUDFLARE_ACCOUNT_ID="fake-account-id")
                with mock.patch.dict(os.environ, env, clear=True):
                    self.assertEqual(cfg.base_url(vendor), url.replace("{account_id}", "fake-account-id"))

    def test_get_provider_resolves_to_openai_compatible_adapter(self):
        for vendor, (url, envs) in TIER1.items():
            with self.subTest(vendor=vendor):
                fake = f"fake-{vendor}-key"
                env = clean_env(**{envs[0]: fake, "CLOUDFLARE_ACCOUNT_ID": "fake-account-id"})
                with mock.patch.dict(os.environ, env, clear=True):
                    provider = get_provider(f"{vendor}:some-model", Config())
                self.assertIsInstance(provider, OpenAICompatibleProvider)
                self.assertEqual(provider.vendor, vendor)
                self.assertEqual(provider.model, "some-model")
                self.assertEqual(provider.base_url, url.replace("{account_id}", "fake-account-id"))
                # The provider picked up its own vendor's key, not a generic one.
                self.assertEqual(provider.headers().get("authorization"), f"Bearer {fake}")

    def test_api_key_reads_each_env_var_in_order(self):
        cfg = Config()
        for vendor, (_, envs) in TIER1.items():
            with self.subTest(vendor=vendor):
                # No key set -> None (keyless OVH relies on this being allowed).
                with mock.patch.dict(os.environ, clean_env(), clear=True):
                    self.assertIsNone(cfg.api_key(vendor))
                # Each listed env var supplies the key on its own.
                for env in envs:
                    with mock.patch.dict(os.environ, clean_env(**{env: "fake-value"}), clear=True):
                        self.assertEqual(cfg.api_key(vendor), "fake-value")
                        self.assertEqual(cfg.api_key_source(vendor), env)
                # First non-empty wins when several are set.
                if len(envs) > 1:
                    both = {env: f"fake-{i}" for i, env in enumerate(envs)}
                    with mock.patch.dict(os.environ, clean_env(**both), clear=True):
                        self.assertEqual(cfg.api_key(vendor), "fake-0")

    def test_cloudflare_base_url_is_a_template_needing_account_id(self):
        # Research §5.2 item 1: {account_id} is substituted from
        # CLOUDFLARE_ACCOUNT_ID; without it, base_url refuses and names the
        # missing setting (never echoing a substituted ID).
        cfg = Config()
        self.assertIn("{account_id}", cfg.base_url_unchecked("cloudflare"))
        with mock.patch.dict(os.environ, clean_env(), clear=True):
            with self.assertRaisesRegex(ValueError, "CLOUDFLARE_ACCOUNT_ID"):
                cfg.base_url("cloudflare")
        with mock.patch.dict(os.environ, clean_env(CLOUDFLARE_ACCOUNT_ID="fake-account-id"), clear=True):
            self.assertEqual(
                cfg.base_url("cloudflare"),
                "https://api.cloudflare.com/client/v4/accounts/fake-account-id/ai/v1",
            )
        with mock.patch.dict(os.environ, clean_env(CLOUDFLARE_ACCOUNT_ID="../evil"), clear=True):
            with self.assertRaisesRegex(ValueError, "not a valid account ID"):
                cfg.base_url("cloudflare")

    def test_ovh_is_keyless(self):
        # Anonymous tier: a missing token must not block a task.
        from freefall.cli import _key_vendor, _vendor_has_key

        self.assertIsNone(_key_vendor("ovh:Qwen2.5-VL-72B-Instruct"))
        with mock.patch.dict(os.environ, clean_env(), clear=True):
            self.assertTrue(_vendor_has_key(Config(), "ovh:Qwen2.5-VL-72B-Instruct"))
            provider = get_provider("ovh:Qwen2.5-VL-72B-Instruct", Config())
        self.assertNotIn("authorization", provider.headers())


class TestDefaultProvider(unittest.TestCase):
    def test_default_provider_is_gemini_free_tier(self):
        # Badar's decision, 2026-12-18: Gemini first (research §7).
        self.assertEqual(Config().provider, "gemini:gemini-3.5-flash-lite")
        self.assertEqual(VENDORS.get("gemini"), "gemini")


if __name__ == "__main__":
    unittest.main()
