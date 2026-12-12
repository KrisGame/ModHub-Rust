import unittest

from agent_check import Invalid, validate_plugins


class PluginPolicy(unittest.TestCase):
    plugin = "tokeneconomizer@modhub-local"

    def test_optional_activation(self):
        validate_plugins({})
        for enabled in (True, False):
            validate_plugins({self.plugin: {"enabled": enabled}})

    def test_unreviewed_settings(self):
        for value in ([], {"other@local": {"enabled": True}}, {"_default": {}},
                      {self.plugin: True}, {self.plugin: {}}, {self.plugin: {"enabled": 1}},
                      {self.plugin: {"enabled": "true"}},
                      {self.plugin: {"enabled": True, "mcp_servers": {}}}):
            with self.subTest(value=value), self.assertRaises(Invalid):
                validate_plugins(value)


if __name__ == "__main__":
    unittest.main()
