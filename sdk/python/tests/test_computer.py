import os
from contextlib import contextmanager
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

from alice_computer import Computer, ToolError, TransportError


HERE = Path(__file__).resolve().parent
WAIT = [{"type": "wait", "duration_ms": 0}]


class ComputerTests(unittest.TestCase):
    @contextmanager
    def client(self, scenario="ok", **options):
        real_popen = subprocess.Popen

        def launch(command, **kwargs):
            self.assertEqual(command[1:], ["--sidecar", "fake sidecar"])
            self.process = real_popen([sys.executable, HERE / "fake_mcp.py", scenario], **kwargs)
            return self.process

        with patch("alice_computer._transport.subprocess.Popen", side_effect=launch):
            with Computer(sidecar_path="fake sidecar", **options) as computer:
                yield computer

    def test_observe_and_act_in_one_session(self):
        with self.client(execution_mode="background_only") as computer:
            query = {"role": "button", "text": "保存", "actionable_only": True}
            view = computer.observe(
                window_id="W:01", semantic=True, compact=True, query=query, wait_ms=500,
                include_screenshot=True,
            )
            self.assertEqual(view.png, b"\x89PNG\r\n\x1a\n")
            self.assertEqual(view.capture_id, "id:opaque/001")
            self.assertEqual(view.data["query"]["matched_count"], 1)
            self.assertEqual(view.data["args"]["query"], query)
            self.assertTrue(view.data["args"]["compact"])
            self.assertEqual(view.data["args"]["wait_ms"], 500)
            self.assertNotIn("id:opaque", repr(view))
            element = view.data["semantic"]["elements"][0]["id"]
            checked = computer.validate(element_id=element)
            self.assertEqual(checked.data["args"], {"element_id": "AX/测试:01"})
            intent = {"operation": "invoke", "element_id": element}
            result = computer.execute(intent, strategy="semantic_only")
            self.assertEqual(result.data["args"], {
                "intent": intent, "strategy": "semantic_only",
                "fallback_policy": "deny", "execution_mode": "background_only",
            })
            screen = computer.screenshot(screen_id="screen:02")
            self.assertEqual(screen.data["args"], {"screen_id": "screen:02"})
            self.assertEqual(screen.capture_id, "id:opaque/001")
            with self.assertRaises(ValueError):
                computer.click(3, 4, capture_id=None)
            click = computer.click(3, 4, capture_id=screen.capture_id)
            self.assertEqual(click.data["request"], 6)
            self.assertEqual(click.data["args"], {
                "actions": [{"type": "click", "button": "left", "x": 3, "y": 4}],
                "capture_id": "id:opaque/001", "include_action_details": False,
                "execution_mode": "background_only",
            })
        self.assertEqual(self.process.returncode, 0)
        with self.assertRaises(RuntimeError):
            computer.health()

    def test_window_capture_rejects_ambiguous_or_unconfirmed_images(self):
        with self.client() as computer:
            for options in ({"window_id": " "}, {"window_id": None}, {"screen_id": "d", "window_id": "w"}):
                with self.assertRaises(ValueError):
                    computer.screenshot(**options)
            with self.assertRaises(ValueError):
                computer.observe(screenshot_scope="window", include_screenshot=True)
            with self.assertRaises(ValueError):
                computer.observe(screenshot_scope="window", window_id="w")
            # A peer claiming support must also confirm the scope on the image.
            with self.assertRaises(TransportError):
                computer.screenshot(window_id="w")

    def test_legacy_peer_never_receives_a_window_capture_request(self):
        with self.client("legacy") as computer:
            with self.assertRaises(ToolError) as caught:
                computer.screenshot(window_id="w")
            self.assertEqual(caught.exception.code, "UNSUPPORTED")
            with self.assertRaises(ToolError):
                computer.observe(window_id="w", screenshot_scope="window", include_screenshot=True)
            self.assertEqual(computer.health().data["request"], 2)

    def test_display_metadata_does_not_request_capture(self):
        with self.client() as computer:
            view = computer.observe(display_metadata=True)
            args = view.data["args"]
            self.assertTrue(args["display_metadata"])
            self.assertFalse(args["screenshot_metadata"])
            self.assertFalse(args["include_screenshot"])
            self.assertIsNone(view.png)
            self.assertIsNone(view.capture_id)

    def test_isolated_browser_wire_arguments_and_png(self):
        with self.client(execution_mode="takeover_only") as computer:
            with self.assertRaises(ValueError):
                computer.browser_prepare(allow_launch=False)
            prepared = computer.browser_prepare(allow_launch=True).data
            self.assertEqual(prepared["args"], {"allow_launch": True})
            target = {"target_id": prepared["target_id"]}
            page = {**target, "tab_id": prepared["tab_id"]}
            tabs = computer.get_browser_state(**target).data
            self.assertEqual(tabs["args"], target)
            self.assertNotIn("snapshot", tabs)
            view = computer.get_browser_state(**page, query="Search", max_elements=8, include_screenshot=True)
            self.assertEqual(view.data["args"], {
                **page, "query": "Search", "max_elements": 8, "include_screenshot": True,
            })
            self.assertEqual(view.png, b"\x89PNG\r\n\x1a\n")
            self.assertIsNone(view.capture_id)
            self.assertEqual(view.data["snapshot"]["coverage"]["skipped_frames"], 1)
            self.assertEqual(view.data["snapshot"]["refs"][0]["frame_depth"], 1)
            ref = view.data["snapshot"]["refs"][0]["ref"]
            for method, args in [
                (computer.browser_type, {**page, "ref": ref, "text": "测试", "replace": True}),
                (computer.browser_click, {**page, "ref": "p2:3"}),
                (computer.browser_pointer, {**page, "ref": "p3:4", "kind": "scroll", "delta_x": -5, "delta_y": 30}),
                (computer.browser_pointer, {**page, "ref": "p4:4", "kind": "hover"}),
                (computer.browser_pointer, {**page, "ref": "p5:2", "kind": "drag", "destination_ref": "p5:3"}),
                (computer.browser_navigate, {**page, "url": "https://example.org/"}),
                (computer.browser_tab, {**target, "action": "new"}),
                (computer.browser_tab, {**target, "action": "close", "tab_id": "T2"}),
                (computer.browser_close, target),
            ]:
                data = method(**args).data
                self.assertEqual(data["name"], method.__name__)
                self.assertEqual(data["args"], args)

    def test_browser_input_stability_budget(self):
        element = {"target_id": "B", "tab_id": "T", "ref": "R"}
        with self.client() as computer:
            for method, args in [(computer.browser_click, {}), (computer.browser_type, {"text": "OK"}),
                                 (computer.browser_press_key, {"key": "Tab"}),
                                 (computer.browser_pointer, {"kind": "drag", "destination_ref": "D"})]:
                for budget in (0, 10000):
                    call = {**element, **args, "wait_ms": budget}
                    reply = method(**call).data
                    self.assertEqual(reply["args"], call)
                    self.assertIs(reply["wait"]["stable"], bool(budget))
                for invalid in (-1, True, 0.3, 10001):
                    with self.assertRaises(ValueError):
                        method(**element, **args, wait_ms=invalid)
            self.assertEqual(computer.health().data["request"], 10)

    def test_browser_events_scope_cursor_redaction_and_stop(self):
        with self.client() as computer:
            events = computer.browser_events
            self.assertIsNone(events(target_id="B", action="start").data["tab_id"])
            self.assertFalse(events(target_id="B", action="read").data["network"])
            self.assertFalse(events(target_id="B", action="stop").data["active"])
            with self.assertRaises(ToolError) as error:
                events(target_id="B", action="read")
            self.assertEqual(error.exception.code, "BROWSER_EVENTS_INACTIVE")
            start = events(target_id="B", action="start", tab_id="T2", network=True).data
            first = events(target_id="B", action="read", after=start["next_after"], limit=1).data
            self.assertTrue(first["has_more"])
            self.assertEqual(first["events"][0]["kind"], "tab_changed")
            second = events(target_id="B", action="read", after=first["next_after"], wait_ms=0).data
            self.assertFalse(second["has_more"] or second["network_partial"])
            self.assertEqual(second["events"], [
                {"seq": 2, "kind": "request", "tab_id": "T2", "origin": "https://example.org",
                 "request_id": "r1", "method": "GET", "resource_type": "Document"},
                {"seq": 3, "kind": "response", "tab_id": "T2", "request_id": "r1", "status": 200,
                 "from_disk_cache": False},
                {"seq": 4, "kind": "finished", "tab_id": "T2", "request_id": "r1",
                 "duration_ms": 18, "encoded_bytes": 0},
            ])
            empty = events(target_id="B", action="read", after=second["next_after"], wait_ms=10000).data
            self.assertEqual((empty["next_after"], empty["timed_out"], empty["events"]), (4, True, []))

    def test_browser_events_reject_mixed_and_out_of_range_options(self):
        with self.client() as computer:
            for action, options in [
                ("unknown", {}), ("start", {"tab_id": ""}), ("start", {"network": 1}),
                ("start", {"limit": 1}), ("start", {"after": 0}), ("read", {"network": False}),
                ("read", {"tab_id": "T"}), ("read", {"after": 2**53}), ("read", {"after": -1}),
                ("read", {"limit": 0}), ("read", {"limit": 257}), ("read", {"wait_ms": False}),
                ("read", {"wait_ms": 10001}), ("stop", {"network": False}), ("stop", {"wait_ms": 0}),
            ]:
                with self.assertRaises(ValueError):
                    computer.browser_events(target_id="B", action=action, **options)
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_events_confirm_scope_and_monotonic_cursor(self):
        for scenario in ("bad_cursor", "wrong_tab", "bad_origin", "wrong_network", "bad_cache", "bad_duration", "bad_size"):
            with self.subTest(scenario=scenario), self.client(scenario) as computer:
                with self.assertRaises(TransportError) as error:
                    computer.browser_events(target_id="B", action="start", tab_id="T", network=True)
                    computer.browser_events(target_id="B", action="read")
                self.assertIs(error.exception.outcome_unknown, scenario == "wrong_network")

    def test_visible_browser_desktop_and_pinned_input(self):
        with self.client() as computer:
            ready = computer.browser_prepare(allow_launch=True, headless=False).data
            self.assertIs(ready["headless"], False)
            page = {"target_id": ready["target_id"], "tab_id": ready["tab_id"]}
            self.assertFalse(computer.browser_desktop(**page, action="inspect").data["active"])
            desktop = computer.browser_desktop(**page, action="activate").data
            self.assertTrue(desktop["active"] and desktop["tab_visible"])
            pin = {"window_id": desktop["window_id"], "browser_target_id": page["target_id"],
                   "browser_tab_id": page["tab_id"]}
            args = computer.act([{"type": "keypress", "keys": ["Tab"]}], **pin).data["args"]
            click = computer.click(1, 2, capture_id="C", **pin).data["args"]
            for key, value in pin.items():
                self.assertEqual((args[key], click[key]), (value, value))
            self.assertFalse(computer.browser_reconnect(target_id=ready["target_id"]).data["headless"])

    def test_browser_desktop_requires_explicit_tab_window_and_input(self):
        with self.client() as computer:
            with self.assertRaises(ValueError):
                computer.browser_prepare(allow_launch=False, profile={"mode": "existing"}, headless=True)
            with self.assertRaises(ValueError):
                computer.browser_prepare(allow_launch=True, headless=0)
            with self.assertRaises(ValueError):
                computer.browser_desktop(target_id="B", tab_id="T", action="open")
            pin = {"window_id": "W", "browser_target_id": "B", "browser_tab_id": "T"}
            for key in pin:
                with self.assertRaises(ValueError):
                    computer.act([{"type": "type", "text": "X"}], **{k: v for k, v in pin.items() if k != key})
            with self.assertRaises(ValueError):
                computer.act([*WAIT, {"type": "screenshot"}], **pin)
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_desktop_mismatch_aborts_session(self):
        for action, scenario in (("inspect", "wrong_window"), ("activate", "wrong_tab")):
            with self.client(scenario) as computer:
                with self.assertRaises(TransportError) as error:
                    computer.browser_desktop(target_id="B", tab_id="T", action=action)
                self.assertIs(error.exception.outcome_unknown, action == "activate")

    def test_browser_keyboard_wire_arguments_and_limits(self):
        element = {"target_id": "B", "tab_id": "T", "ref": "input"}
        with self.client() as computer:
            for mode, text in [("insert_text", "输入"), ("keystrokes", " ~Az9!" + "x" * 250)]:
                args = dict(element, text=text, mode=mode, replace=True)
                self.assertEqual(computer.browser_type(**args).data["args"], args)
            for key in ("Enter", "Tab", "Shift+Tab", "Escape", "Backspace", "Delete", "ArrowUp",
                        "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "Space"):
                args = dict(element, key=key)
                reply = computer.browser_press_key(**args).data
                self.assertEqual(reply["name"], "browser_press_key")
                self.assertEqual(reply["args"], args)
            for text in ("", "\n", "a\n", "\x1f", "\x7f", "é", "x" * 257):
                with self.assertRaises(ValueError):
                    computer.browser_type(**element, text=text, mode="keystrokes")
            with self.assertRaises(ValueError):
                computer.browser_type(**element, text="abc", mode="auto")
            for key, ref in [("Ctrl+L", "field"), ("enter", "field"), ("Tab", " ")]:
                with self.assertRaises(ValueError):
                    computer.browser_press_key(**dict(element, ref=ref), key=key)
            self.assertEqual(computer.health().data["request"], 17)

    def test_browser_keyboard_no_fallback_or_implicit_reconnect(self):
        element = {"target_id": "B", "tab_id": "T", "ref": "input"}
        with self.client("key_failed") as computer:
            for method, args in [(computer.browser_type, {"text": "Ab", "mode": "keystrokes"}),
                                 (computer.browser_press_key, {"key": "Enter"})]:
                with self.assertRaises(ToolError) as error:
                    method(**element, **args)
                self.assertEqual(error.exception.code, "BROWSER_DISCONNECTED")
                self.assertTrue(error.exception.outcome_unknown)
            self.assertEqual(computer.health().data["request"], 4)
        with self.client("wrong_tab") as computer:
            with self.assertRaises(TransportError) as error:
                computer.browser_press_key(**element, key="Enter")
            self.assertTrue(error.exception.outcome_unknown)

    def test_browser_scoped_snapshot_and_continuation(self):
        page = {"target_id": "B", "tab_id": "T"}
        with self.client() as computer:
            frame = computer.get_browser_state(**page).data["snapshot"]["content_refs"][0]
            self.assertEqual((frame["role"], frame["origin"]), ("iframe", "https://frame.example"))
            args = dict(page, scope_ref=frame["ref"], query="Search", max_elements=1)
            scoped = computer.get_browser_state(**args).data
            self.assertEqual(scoped["args"], args)
            self.assertEqual(scoped["snapshot"]["frame_origin"], frame["origin"])
            args = dict(page, continuation=scoped["snapshot"]["continuation"], include_screenshot=True)
            next_view = computer.get_browser_state(**args)
            self.assertEqual(next_view.data["args"], args)
            self.assertIsNone(next_view.data["snapshot"]["continuation"])
            self.assertIsNotNone(next_view.png)

    def test_browser_snapshot_conflicts_are_rejected_locally(self):
        with self.client() as computer:
            for args in [
                {"scope_ref": "S"}, {"continuation": "C"}, {"tab_id": "T", "continuation": ""},
                {"tab_id": "T", "scope_ref": " "}, {"tab_id": "T", "scope_ref": "S", "query": "q", "wait_ms": 0},
                *[dict(tab_id="T", continuation="C", **option) for option in (
                    {"scope_ref": "S"}, {"query": "q"}, {"wait_ms": 0}, {"max_elements": 1},
                )],
            ]:
                with self.assertRaises(ValueError):
                    computer.get_browser_state(target_id="B", **args)
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_reconnect_explicitly_rotates_target_and_tabs(self):
        for profile in [{"mode": "isolated_new"}, {"mode": "isolated_named", "name": "sample"}, {"mode": "existing"}]:
            with self.subTest(profile=profile), self.client() as computer:
                ready = computer.browser_prepare(allow_launch=profile["mode"] != "existing", profile=profile).data
                binding = computer.browser_reconnect(target_id=ready["target_id"]).data
                self.assertEqual(binding["args"], {"target_id": ready["target_id"]})
                self.assertEqual(binding["profile"], profile["mode"])
                self.assertNotEqual(binding["target_id"], ready["target_id"])
                self.assertNotEqual(binding["tab_id"], ready["tab_id"])
                with self.assertRaises(ToolError) as error:
                    computer.get_browser_state(target_id=ready["target_id"])
                self.assertEqual(error.exception.code, "BROWSER_TARGET_STALE")
                self.assertEqual(computer.get_browser_state(target_id=binding["target_id"]).data["tabs"], binding["tabs"])

    def test_browser_reconnect_invalid_binding_leaves_outcome_unknown(self):
        for scenario in ("same_target", "same_tab", "changed_profile", "changed_headless"):
            with self.subTest(scenario=scenario), self.client(scenario) as computer:
                with self.assertRaises(ValueError):
                    computer.browser_reconnect(target_id=" ")
                initial = computer.browser_prepare(allow_launch=True).data
                with self.assertRaises(TransportError) as error:
                    computer.browser_reconnect(target_id=initial["target_id"])
                self.assertTrue(error.exception.outcome_unknown)

    def test_browser_profiles_match_launch_consent_and_persistence(self):
        with self.client() as computer:
            for profile in [
                {"mode": "isolated_new"}, {"mode": "isolated_named", "name": "A-b_" * 12}, {"mode": "existing"},
            ]:
                mode = profile["mode"]
                args = {"allow_launch": mode != "existing", "profile": profile}
                ready = computer.browser_prepare(**args).data
                self.assertEqual(ready["args"], args)
                self.assertEqual(ready["profile"], mode)
                self.assertIs(ready["headless"], None if mode == "existing" else True)
                self.assertEqual(ready["lifecycle"], {
                    "process_ends_with_session": mode != "existing",
                    "profile_persists_after_session": mode != "isolated_new",
                })
                self.assertTrue(computer.browser_close(target_id=ready["target_id"]).data["closed"])

    def test_browser_invalid_profiles_fail_before_dispatch(self):
        with self.client() as computer:
            for launch, profile in [
                (True, {"mode": "existing"}), (False, {"mode": "isolated_new"}),
                (False, {"mode": "isolated_named", "name": "test"}),
                (False, {"mode": "existing", "endpoint": "invalid"}), (1, {"mode": "isolated_new"}),
                (True, {"mode": "isolated_named"}), (True, {"mode": "other"}),
                *[(True, {"mode": "isolated_named", "name": s}) for s in (
                    "", "_name", "-test", "文档", "../test", "test\n", "x" * 49,
                )],
            ]:
                with self.assertRaises(ValueError):
                    computer.browser_prepare(allow_launch=launch, profile=profile)
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_unconfirmed_binding_is_unknown(self):
        for scenario in ("wrong_profile", "wrong_headless", "wrong_lifecycle"):
            with self.subTest(scenario=scenario), self.client(scenario) as computer:
                with self.assertRaises(TransportError) as caught:
                    computer.browser_prepare(allow_launch=False, profile={"mode": "existing"})
                self.assertTrue(caught.exception.outcome_unknown)

    def test_desktop_file_actions_force_background_and_return_distinct_receipts(self):
        for scenario, backend in [("ok", "mac-native"), ("desktop_win", "win-native")]:
            with self.subTest(backend=backend), self.client(scenario, execution_mode="takeover_only") as computer:
                files = [HERE / "private.txt"]
                opened = computer.open_files(window_id="desk", files=files)
                dropped = computer.drop_files(window_id="desk", files=files * 32, x=0, y=17.5)
                for result, action, verified in [(opened, "open_files", False), (dropped, "drop_files", True)]:
                    self.assertEqual(result.data, {
                        "final_outcome": "performed", "fallback_used": False,
                        "verification": {"detail": f"backend={backend}; route=background_{action}",
                                         "verified": verified},
                    })
                    self.assertIsNone(result.png)
                self.assertEqual(computer.health().data["request"], 4)

    def test_desktop_file_actions_validate_locally(self):
        class PrivatePath:
            def __fspath__(self):
                raise OSError("/private/secret.txt")

        files = [HERE / "private.txt"]
        with self.client() as computer:
            for selection in [[], files * 33, "private", ["private.txt"], ["/tmp/pri\0vate"], [PrivatePath()]]:
                with self.assertRaises(ValueError) as error:
                    computer.open_files(window_id="desk", files=selection)
                self.assertNotIn("private", str(error.exception))
                self.assertIsNone(error.exception.__context__)
            with self.assertRaises(ValueError):
                computer.open_files(window_id="  ", files=files)
            for coordinate in [True, -1, float("nan"), float("inf"), "private"]:
                with self.assertRaises(ValueError):
                    computer.drop_files(window_id="desk", files=files, x=0, y=coordinate)
            self.assertEqual(computer.health().data["request"], 2)

    def test_desktop_file_errors_are_redacted_and_never_replayed(self):
        files = [HERE / "private.txt"]
        with self.client("desktop_file_error") as computer:
            for deliver in (computer.open_files, computer.drop_files):
                point = {} if deliver == computer.open_files else {"x": 0, "y": 17.5}
                with self.assertRaises(ToolError) as error:
                    deliver(window_id="desk", files=files, **point)
                failure = error.exception
                self.assertTrue(failure.outcome_unknown)
                self.assertFalse(failure.retryable)
                self.assertNotIn("private", str(failure) + str(failure.data) + failure.message)
                self.assertIsNone(failure.__context__)
            self.assertEqual(computer.health().data["request"], 4)
        for scenario in ("desktop_bad_route", "desktop_unverified", "desktop_fallback",
                         "desktop_win_wrong_operation", "desktop_win_suffix"):
            with self.client(scenario) as computer:
                with self.assertRaises(TransportError) as error:
                    computer.drop_files(window_id="desk", files=files, x=0, y=17.5)
                self.assertTrue(error.exception.outcome_unknown)
                self.assertNotIn("private", str(error.exception))

    def test_browser_file_actions_expose_only_confirmed_metadata(self):
        page = {"target_id": "B", "tab_id": "T"}
        with self.client() as computer:
            upload = computer.browser_set_input_files(
                **page, ref="file", files=[HERE / "fake_mcp.py", str(HERE / "test_computer.py")],
            )
            self.assertEqual(upload.data, {**page, "effect": "dispatched", "file_count": 2})
            saved = computer.browser_download(**page, ref="download", destination_root=HERE)
            self.assertEqual(saved.data, {**page, "effect": "dispatched", "download_id": "doc_1.txt", "bytes": 0})

    def test_browser_drop_files_uses_distinct_action_and_snapshot_of_files(self):
        page = {"target_id": "B", "tab_id": "T"}
        with self.client("drop") as computer:
            refs = computer.get_browser_state(**page).data["snapshot"]["refs"]
            zone, = [r for r in refs if "drop_files" in r["actions"]]

            class FirstFile:
                def __fspath__(self):
                    files.clear()
                    return str(HERE / "first.txt")

            files = [FirstFile(), *(HERE / f"sample-{i}.txt" for i in range(31))]
            dropped = computer.browser_drop_files(**page, ref=zone["ref"], files=files)
            self.assertEqual(dropped.data, {**page, "effect": "dispatched", "file_count": 32})
            self.assertIsNone(dropped.png)
            self.assertEqual(computer.health().data["request"], 4)

    def test_browser_invalid_file_requests_never_dispatched(self):
        element = {"target_id": "B", "tab_id": "T", "ref": "file"}
        with self.client() as computer:
            for files in ([], [HERE] * 33, ["private"], [str(HERE) + "\0private"], str(HERE)):
                for action in (computer.browser_set_input_files, computer.browser_drop_files):
                    with self.assertRaises(ValueError) as caught:
                        action(**element, files=files)
                    self.assertNotIn("private", str(caught.exception))
            with self.assertRaises(ValueError):
                computer.browser_download(**element, destination_root="relative")
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_file_mismatches_are_unknown(self):
        element = {"target_id": "B", "tab_id": "T", "ref": "file"}
        for scenario in ("wrong_target", "wrong_tab", "wrong_count", "wrong_id_path", "wrong_bytes", "file_unknown"):
            with self.subTest(scenario=scenario), self.client(scenario) as computer:
                with self.assertRaises(TransportError) as caught:
                    if scenario in ("wrong_count", "wrong_target"):
                        computer.browser_set_input_files(**element, files=[HERE / "fake_mcp.py"])
                    else:
                        computer.browser_download(**element, destination_root=HERE)
                self.assertTrue(caught.exception.outcome_unknown)

    def test_browser_drop_files_unknown_outcome_for_unconfirmed_delivery(self):
        for scenario in ("wrong_target", "wrong_tab", "wrong_count", "file_unknown"):
            with self.subTest(scenario=scenario), self.client(scenario) as computer:
                with self.assertRaises(TransportError) as caught:
                    computer.browser_drop_files(target_id="B", tab_id="T", ref="zone", files=[HERE / "fake_mcp.py"])
                self.assertTrue(caught.exception.outcome_unknown)
                self.assertNotIn(str(HERE), str(caught.exception))

    def test_browser_file_errors_redact_payload_without_replay(self):
        element = {"target_id": "B", "tab_id": "T", "ref": "file"}
        with self.client("file_error") as computer:
            for method, args in [
                (computer.browser_set_input_files, {"files": [HERE / "fake_mcp.py"]}),
                (computer.browser_drop_files, {"files": [HERE / "fake_mcp.py"]}),
                (computer.browser_download, {"destination_root": HERE}),
            ]:
                with self.assertRaises(ToolError) as caught:
                    method(**element, **args)
                error = caught.exception
                self.assertEqual(error.code, "BROWSER_FILE_FAILED")
                self.assertTrue(error.outcome_unknown)
                self.assertFalse(error.retryable)
                self.assertEqual(error.message, "")
                self.assertNotIn(str(HERE), str(error) + str(error.data))
                self.assertNotIn("private bytes", str(error.data))
            self.assertEqual(computer.health().data["request"], 5)

    def test_browser_drag_rejects_invalid_endpoints_or_deltas_before_dispatch(self):
        with self.client() as computer:
            for args in [
                {"kind": "drag", "ref": "A"},
                {"kind": "drag", "ref": "", "destination_ref": "B"},
                {"kind": "drag", "ref": "A", "destination_ref": " "},
                {"kind": "drag", "ref": "A", "destination_ref": "A"},
                {"kind": "drag", "ref": "A", "destination_ref": "B", "delta_y": 20},
                {"kind": "scroll", "ref": "A", "destination_ref": "B", "delta_x": -1},
            ]:
                with self.assertRaises(ValueError):
                    computer.browser_pointer(target_id="B", tab_id="T", **args)
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_dialog_inspect_answer_and_dismiss(self):
        page = {"target_id": "B", "tab_id": "T"}
        with self.client() as computer:
            dialog = computer.browser_dialog(**page, action="inspect").data["dialog"]
            self.assertEqual(dialog, {"kind": "prompt", "dialog_id": "D", "message": "Name?"})
            for answer in ("", "😀" * 1024):
                result = computer.browser_dialog(**page, action="accept", dialog_id="D", prompt_text=answer)
                self.assertEqual(result.data, {**page, "effect": "dispatched"})
            dismissed = computer.browser_dialog(**page, action="dismiss", dialog_id=dialog["dialog_id"])
            self.assertEqual(dismissed.data, {**page, "effect": "dispatched"})

    def test_browser_dialog_none_and_validation(self):
        page = {"target_id": "B", "tab_id": "T"}
        with self.client("none") as computer:
            self.assertIsNone(computer.browser_dialog(**page, action="inspect").data["dialog"])
            for args in [
                {"action": "inspect", "dialog_id": "D"},
                {"action": "dismiss", "dialog_id": "D", "prompt_text": ""},
                {"action": "accept"},
                {"action": "accept", "dialog_id": "D", "prompt_text": "😀" * 1024 + "x"},
            ]:
                with self.assertRaises(ValueError):
                    computer.browser_dialog(**page, **args)
            with self.assertRaises(ToolError) as stale:
                computer.browser_dialog(**page, action="dismiss", dialog_id="stale")
            self.assertFalse(stale.exception.outcome_unknown)
            self.assertEqual(computer.health().data["request"], 4)

    def test_browser_dialog_unknown_result_never_replays_or_echoes_prompt(self):
        with self.client("dialog_unknown") as computer:
            with self.assertRaises(ToolError) as caught:
                computer.browser_dialog(target_id="B", tab_id="T", action="accept",
                                        dialog_id="D", prompt_text="private answer")
            error = caught.exception
            self.assertEqual(error.code, "BROWSER_DIALOG_OPEN")
            self.assertTrue(error.outcome_unknown)
            self.assertFalse(error.retryable)
            self.assertNotIn("private answer", str(error) + repr(error.data))
            self.assertEqual(computer.health().data["request"], 3)

    def test_browser_dialog_missing_inspection_is_read_only(self):
        with self.client("missing") as computer:
            with self.assertRaises(TransportError) as caught:
                computer.browser_dialog(target_id="B", tab_id="T", action="inspect")
            self.assertFalse(caught.exception.outcome_unknown)

    def test_browser_dialog_wrong_tab_does_not_confirm_dispatch(self):
        with self.client("wrong_tab") as computer:
            with self.assertRaises(TransportError) as caught:
                computer.browser_dialog(target_id="B", tab_id="T", action="dismiss", dialog_id="D")
            self.assertTrue(caught.exception.outcome_unknown)

    def test_browser_wait_once_or_until_query_matches(self):
        page = {"target_id": "B", "tab_id": "T"}
        with self.client() as computer:
            for wait_ms, query in ((0, "Search"), (50, "Missing"), (10000, "Search")):
                args = dict(page, wait_ms=wait_ms, query=query, include_screenshot=True)
                view = computer.get_browser_state(**args)
                self.assertEqual(view.data["args"], args)
                self.assertEqual(view.data["wait"]["timed_out"], query == "Missing")
                self.assertEqual(view.data["wait"]["attempts"], 2 if wait_ms else 1)
                self.assertEqual(view.png, b"\x89PNG\r\n\x1a\n")
            for invalid in (-1, 10001, True, 0.5):
                with self.assertRaises(ValueError):
                    computer.get_browser_state(**page, query="Search", wait_ms=invalid)
            with self.assertRaises(ValueError):
                computer.get_browser_state(**page, wait_ms=0)
            with self.assertRaises(ValueError):
                computer.get_browser_state(target_id="B", query="Search", wait_ms=500)
            self.assertEqual(computer.health().data["request"], 5)

    def test_browser_requires_tab_for_page_options_and_close(self):
        with self.client() as computer:
            with self.assertRaises(ValueError):
                computer.get_browser_state(target_id="B", include_screenshot=True)
            with self.assertRaises(ValueError):
                computer.get_browser_state(target_id="B", tab_id="T", max_elements=257)
            with self.assertRaises(ValueError):
                computer.browser_tab(target_id="B", action="close")
            with self.assertRaises(ValueError):
                computer.browser_tab(target_id="B", action="new", tab_id="T")
            self.assertEqual(computer.health().data["request"], 2)

    def test_browser_ref_errors_do_not_replay(self):
        with self.client("stale") as computer:
            with self.assertRaises(ToolError) as caught:
                computer.browser_click(target_id="B", tab_id="T", ref="p1:2")
            self.assertEqual(caught.exception.code, "BROWSER_REF_STALE")
            self.assertFalse(caught.exception.outcome_unknown)
            self.assertNotIn("private", str(caught.exception))
            self.assertEqual(computer.health().data["request"], 3)

    def test_browser_unconfirmed_dispatch_is_unknown(self):
        with self.client("missing") as computer:
            with self.assertRaises(TransportError) as caught:
                computer.browser_type(target_id="B", tab_id="T", ref="p1:2", text="private")
            self.assertTrue(caught.exception.outcome_unknown)
            self.assertNotIn("private", str(caught.exception))
            with self.assertRaises(RuntimeError):
                computer.health()

    def test_batch_failure_preserves_progress_without_replaying(self):
        with self.client("partial") as computer:
            with self.assertRaises(ToolError) as caught:
                computer.act([{"type": "type", "text": "hello"}, {"type": "keypress", "keys": ["enter"]}])
            error = caught.exception
            self.assertEqual(error.code, "ACTION_FAILED")
            self.assertEqual(error.action_index, 1)
            self.assertTrue(error.outcome_unknown)
            self.assertFalse(error.retryable)
            self.assertEqual(error.actions, [{"index": 0, "outcome": "performed"}])
            self.assertNotIn("private details", str(error))
            self.assertEqual(computer.health().data["request"], 3)

    def test_explicit_mode_override_only_affects_one_call(self):
        with self.client(execution_mode="background_only") as computer:
            override = computer.act(WAIT, execution_mode="takeover_only")
            self.assertEqual(override.data["args"]["execution_mode"], "takeover_only")
            self.assertEqual(computer.act(WAIT).data["args"]["execution_mode"], "background_only")

    def test_semantic_failure_without_error_field(self):
        with self.client("unknown") as computer:
            with self.assertRaises(ToolError) as caught:
                computer.execute({"operation": "invoke", "element_id": "AX/测试:01"})
            self.assertTrue(caught.exception.outcome_unknown)
            self.assertEqual(caught.exception.message, "private details")

    def check_transport_failure(self, scenario):
        with self.client(scenario) as computer:
            if scenario in ("timeout", "blocked_write"):
                computer._stdio.timeout = 0.2
            with self.assertRaises(TransportError) as caught:
                if scenario == "blocked_write":
                    computer.act([{"type": "type", "text": "x" * 2_000_000}])
                else:
                    computer.act(WAIT)
            self.assertTrue(caught.exception.outcome_unknown)
            self.assertIsNotNone(self.process.poll())
            with self.assertRaises(RuntimeError):
                computer.act(WAIT)

    def test_bad_response_id(self):
        self.check_transport_failure("wrong_id")

    def test_corrupt_image(self):
        self.check_transport_failure("invalid_image")

    def test_eof(self):
        self.check_transport_failure("eof")

    def test_timeout(self):
        self.check_transport_failure("timeout")

    def test_timeout_while_writing_to_full_pipe(self):
        self.check_transport_failure("blocked_write")

    def test_invalid_options(self):
        for timeout in (0, -1, float("inf"), float("nan")):
            with self.assertRaises(ValueError):
                Computer(timeout=timeout)
        with self.assertRaises(ValueError):
            Computer(execution_mode="invalid")


class LocalAdapterTests(unittest.TestCase):
    def test_mcp_with_synthetic_sidecar(self):
        mcp = os.environ.get("ALICE_MCP_PATH")
        fixture = os.environ.get("ALICE_FIXTURE_PATH")
        if not mcp or not fixture:
            self.skipTest("Set ALICE_MCP_PATH and ALICE_FIXTURE_PATH for the Rust fixture")
        self.assertTrue(mcp and Path(mcp).is_absolute())
        self.assertTrue(fixture and Path(fixture).is_absolute())
        with Computer(mcp, sidecar_path=fixture) as computer:
            layout = computer.observe(display_metadata=True)
            self.assertEqual(layout.data["display_topology"]["primary_display_id"], "primary")
            self.assertIsNone(layout.data["screenshot"])
            self.assertIsNone(layout.png)
            isolated = computer.screenshot(window_id="w")
            self.assertEqual(isolated.data["metadata"]["capture_scope"], "window")
            self.assertEqual(isolated.data["metadata"]["capture_window_id"], "w")
            self.assertTrue(isolated.png and isolated.capture_id)
            meta = computer.observe(window_id="w", screenshot_scope="window", screenshot_metadata=True)
            self.assertIsNone(meta.png)
            self.assertIsNone(meta.capture_id)
            self.assertEqual(meta.data["screenshot"]["capture_scope"], "window")
            scoped = computer.observe(window_id="w", screenshot_scope="window", include_screenshot=True)
            self.assertTrue(scoped.png and scoped.capture_id != isolated.capture_id)
            view = computer.observe(
                window_id="w", semantic=True, compact=True, include_screenshot=True,
                query={"text": "Save", "actionable_only": True}, wait_ms=500,
            )
            elements = view.data["semantic"]["elements"]
            self.assertEqual([element["name"] for element in elements], ["Save"])
            self.assertEqual(view.data["query"]["matched_count"], 1)
            self.assertNotIn("child_ids", elements[0])
            self.assertTrue(view.png.startswith(b"\x89PNG\r\n\x1a\n"))
            self.assertEqual(view.png[16:24], b"\x00\x00\x00\x01" * 2)  # IHDR 1x1
            self.assertTrue(view.capture_id)
            valid = computer.validate(window_id="w", element_id=elements[0]["id"])
            self.assertTrue(valid.data["valid"])
            # The fixture is only one pixel wide. Even a rejected click consumes its ID.
            for expected in ("INVALID_ACTION", "STALE_CAPTURE"):
                with self.assertRaises(ToolError) as caught:
                    computer.click(1, 0, capture_id=view.capture_id)
                self.assertEqual(caught.exception.code, expected)

    def test_mcp_without_desktop(self):
        binary = "alice-computer-mcp.exe" if os.name == "nt" else "alice-computer-mcp"
        target = Path(os.environ.get("CARGO_TARGET_DIR", HERE.parents[2] / "target"))
        candidates = (target / "debug" / binary, target / "release" / binary)
        mcp = os.environ.get("ALICE_MCP_PATH") or next((p for p in candidates if p.is_file()), None)
        if mcp is None:
            self.skipTest("Run cargo build -p alice-computer-mcp first")
        with Computer(mcp, target / "nonexistent-test-sidecar") as computer:
            tools = {tool["name"]: tool["inputSchema"].get("properties", {}) for tool in computer.tools()}
            self.assertIn("computer_observe", tools)
            self.assertIn("headless", tools["browser_prepare"])
            self.assertIn("browser_target_id", tools["computer_use"])
            self.assertIn("browser_tab_id", tools["computer_use"])
            for name in ("browser_click", "browser_type", "browser_press_key", "browser_pointer"):
                self.assertIn("wait_ms", tools[name])
            for method, args in [
                (computer.browser_events, {"action": "read", "after": 0, "limit": 1, "wait_ms": 0}),
                (computer.browser_desktop, {"action": "inspect", "tab_id": "absent"}),
            ]:
                with self.assertRaises(ToolError) as caught:
                    method(target_id="absent", **args)
                self.assertIn(caught.exception.code, ("BROWSER_TARGET_STALE", "APPROVAL_REQUIRED"))
            with self.assertRaises(ToolError) as caught:
                computer.act([])
            self.assertEqual(caught.exception.code, "INVALID_ARGUMENTS")
            reply = computer.act(WAIT, include_screenshot=False)
            self.assertEqual(reply.data["actions"][0]["status"], "performed")
            self.assertIsNone(reply.png)
            self.assertIsNone(reply.capture_id)
