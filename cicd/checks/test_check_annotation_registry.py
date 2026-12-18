#!/usr/bin/env python3
"""Regression tests for the annotation registration CI gate."""
import unittest

from check_annotation_registry import REGISTRY, raw_reads, registered_keys, violations


class AnnotationGuardTests(unittest.TestCase):
    def test_duplicate_registration_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            registered_keys('''define_annotations! {
                ONE => "edgion.io/enable", Operator, [Gateway];
                TWO => "edgion.io/enable", Operator, [HTTPRoute];
            }''')

    def test_only_declarations_register_keys(self):
        source = '''
            define_annotations! {
                /// FAKE => "edgion.io/comment", Operator, [Gateway];
                ENABLE => "edgion.io/enable", Operator, [Gateway];
                PREFIX => "edgion.io/tag.", Prefix, [TLSRoute];
            }
            const UNLISTED: &str = "edgion.io/unlisted";
        '''
        keys = registered_keys(source)
        self.assertEqual(set(keys), {"edgion.io/enable", "edgion.io/tag."})
        self.assertEqual(keys["edgion.io/enable"], ("ENABLE", "Operator"))
        self.assertEqual(list(violations(REGISTRY, source, keys)),
                         [f"{REGISTRY}:7: unregistered annotation literal edgion.io/unlisted"])

    def test_inline_access_and_raw_string(self):
        source = '''
            /* "edgion.io/comment" */
            annotations.get("edgion.io/valid");
            annotations.insert(r#"edgion.io/new"#.into(), value);
            annotations.remove("edgion.io/unlisted");
            let message = "Unsupported edgion.io/OtherKind";
        '''
        self.assertEqual(list(violations("src.rs", source, {"edgion.io/valid"})), [
            "src.rs:3: use the generated key instead of inline edgion.io/valid",
            "src.rs:4: unregistered annotation literal edgion.io/new",
            "src.rs:5: unregistered annotation literal edgion.io/unlisted",
        ])

    def test_raw_operator_reads_require_typed_owner(self):
        source = '''
            owner.annotation(key::RETRY);
            // map.get(RETRY)
            map.get(edgion::RETRY);
            map.contains_key(
                RETRY
            );
            map.get(SYSTEM_KEY);
        '''
        self.assertEqual(list(raw_reads("src.rs", source, {"RETRY"})), [
            "src.rs:4: use owner.annotation(key::RETRY) for typed reads",
            "src.rs:5: use owner.annotation(key::RETRY) for typed reads",
        ])

    def test_non_annotation_exemption_requires_matching_usage(self):
        source = '''
            options.get("edgion.io/cert-provider");
            annotations.get("edgion.io/cert-provider");
            annotations.get("edgion.io/v1");
            options.get("edgion.io/new");
        '''
        self.assertEqual(len(list(violations("src.rs", source, set()))), 3)


if __name__ == "__main__":
    unittest.main()
