"""Model-only fixture checks. Synthetic fixtures require no host clock claim."""
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT.parent / "lib"))
from ordering import prepare as merge
from trace_input import load
from tlc import run
from verdict import interpret
import schema
from prepare import prepare


class ModelContracts(unittest.TestCase):
    def setUp(self):
        manifest = json.loads((ROOT / "manifest.json").read_text())
        self.settings = manifest["profiles"]["callback"] | {
            "model": manifest["model"], "actions": manifest["actions"]}
        self.output = Path(os.environ["TRACE_TEST_RESULTS"]) / self._testMethodName
        self.output.mkdir(parents=True, exist_ok=True)

    def tools(self):
        return (os.environ["TLA_JAR"], os.environ["COMMUNITY_JAR"],
                os.environ.get("JAVA", "java"), os.environ.get("JAVAC", "javac"))

    def fixture(self, name):
        events, errors = load([ROOT / "fixtures" / (name + ".ndjson")], self.settings, "fixture")
        settings = self.settings
        if name == "attempt-without-transmission":
            settings = settings | {"max_requests": 6}
        domains = schema.validate(events, settings)
        events = merge(events)
        with tempfile.TemporaryDirectory(prefix="callback-fixture-") as directory:
            work = Path(directory)
            for path in ROOT.glob("*.tla"):
                shutil.copyfile(path, work / path.name)
            shutil.copyfile(ROOT.parent / "lib/TraceValidation.tla", work / "TraceValidation.tla")
            trace = work / "events.ndjson"
            trace.write_text("".join(json.dumps(e) + "\n" for e in events))
            config = prepare(work, trace, domains, self.settings)
            result = run(work / "Trace.tla", config, trace, self.output, *self.tools())
            verdict = interpret(events, result, (self.output / "tlc.log").read_text())
        verdict["completeness_errors"] = errors
        verdict["accepted"] &= not errors
        (self.output / "verdict.json").write_text(json.dumps(verdict, indent=2) + "\n")
        return verdict

    def rejected(self, name, action):
        verdict = self.fixture(name)
        self.assertTrue(verdict["rejected"], verdict)
        self.assertFalse(verdict["accepted"])
        self.assertEqual(verdict["first_unmatched"]["action"], action)

    def test_reused_memory(self):
        self.rejected("reused-memory", "MemorySend")

    def test_receipt_overwritten(self):
        self.rejected("receipt-overwritten", "OperationError")

    def test_wrong_send_token(self):
        self.rejected("wrong-send-token", "Send")

    def test_duplicate_decoded(self):
        self.rejected("duplicate-decoded", "ReceiveDecoded")

    def test_failed_operation(self):
        self.rejected("failed-operation", "OperationError")

    def test_after_complete(self):
        self.rejected("after-complete", "ValidateResponse")

    def test_early_decode_reply(self):
        self.rejected("early-decode-reply", "ServerReply")

    def test_trace_good(self):
        self.assertTrue(self.fixture("good")["accepted"])

    def test_validated_response_does_not_resume(self):
        # Every reached state is checked against NoImplicitResume before the
        # terminal witness, including both successful nested validations.
        verdict = self.fixture("good")
        self.assertTrue(verdict["accepted"])
        text = (self.output / "tlc.log").read_text()
        self.assertNotIn("Invariant NoImplicitResume is violated.", text)

    def test_trace_wrong_order(self):
        self.rejected("wrong-order", "ReleaseBorrow")

    def test_trace_missing_step(self):
        self.rejected("missing-step", "MemoryReply")

    def test_trace_extra_step(self):
        self.rejected("extra-step", "MemoryReceive")

    def test_trace_wrong_request_id(self):
        self.rejected("wrong-request-id", "MemoryReply")

    def test_trace_wrong_memory_address(self):
        self.rejected("wrong-memory-address", "MemorySend")

    def test_memory_receive_requires_success(self):
        self.rejected("memory-receive-error", "MemoryReceive")

    def test_launch_rejection_requires_error(self):
        self.rejected("launch-reject-success", "LaunchCapabilityReject")

    def test_launch_rejection_requires_sandbox(self):
        self.rejected("launch-reject-sandbox", "LaunchCapabilityReject")

    def test_launch_rejection_requires_operation(self):
        self.rejected("launch-reject-operation", "LaunchCapabilityReject")

    def test_trace_wrong_role(self):
        with self.assertRaisesRegex(ValueError, "wrong role"):
            self.fixture("wrong-role")

    def test_attempt_without_transmission_consumed(self):
        verdict = self.fixture("attempt-without-transmission")
        self.assertTrue(verdict["rejected"], verdict)
        self.assertEqual(verdict["first_unmatched"]["action"], "TestComplete")
        self.assertEqual(verdict["consumed"], verdict["events"] - 1)

    def test_callback_reject(self):
        self.rejected("callback-reject", "CallbackReject")

    def test_decode_reject(self):
        self.rejected("decode-reject", "DecodeReject")

    def test_memory_reject(self):
        # A reported length mismatch is a valid failure transition; the
        # subsequent successful CallbackResult must then be refused.
        self.rejected("memory-reject", "CallbackResult")

    def test_callback_reply_reject(self):
        self.rejected("callback-reply-reject", "CallbackReplyReject")

    def test_decode_rejection_consumed_after_response(self):
        self.rejected("decode-reject-valid", "ValidateDecoded")

    def test_callback_length_rejection_consumed(self):
        self.rejected("callback-length-consistent", "QueueCallback")

    def test_callback_length_rejection_contradiction(self):
        self.rejected("callback-length-contradiction", "CallbackReplyReject")

    def test_trace_cut_off(self):
        verdict = self.fixture("cut-off")
        self.assertFalse(verdict["accepted"])
        self.assertIn("absent end", verdict["completeness_errors"])

    def receipt(self, invariant, expected, history=False):
        with tempfile.TemporaryDirectory(prefix="receipt-fixture-") as directory:
            work = Path(directory)
            shutil.copyfile(ROOT / "RoutedRequest.tla", work / "RoutedRequest.tla")
            module = work / "Receipt.tla"
            module.write_text(
                "---- MODULE Receipt ----\nEXTENDS RoutedRequest\n"
                + ("VARIABLE observed\n"
                "ProbeInit == Init /\\ observed = FALSE\n"
                "ProbeNext == Next /\\ observed' = (observed \\/ "
                "s'.custody \\in {\"error\", \"error-observed\"})\n"
                "NoCleanAfterError == observed => s.custody # \"collected\"\n"
                if history else "") +
                "BeforeClose == s.phase < 8 => ~ENABLED FinishReceipt\n"
                "AfterClose == ~ENABLED FinishReceipt\n====\n")
            config = work / "Receipt.cfg"
            config.write_text(
                ("INIT ProbeInit\nNEXT ProbeNext\n" if history else
                 "INIT Init\nNEXT Next\n") +
                "CHECK_DEADLOCK FALSE\nINVARIANT " + invariant +
                "\nCONSTANTS\nRequestDeadline=TRUE\nEventRetention=TRUE\n"
                "ConnectionGuard=TRUE\nCollectionGuard=TRUE\nNestedReadService=TRUE\n")
            trace = work / "fixture.json"
            trace.write_text('{"kind":"core-receipt-guard"}\n')
            result = run(module, config, trace, self.output, *self.tools())
            text = (self.output / "tlc.log").read_text()
        self.assertIsNone(result["resource_failure"])
        self.assertTrue(result["state_directory_removed"])
        self.assertEqual(result["exit"], expected)
        self.assertGreater(result["states"], 0)
        if expected == 12:
            self.assertIn(f"Invariant {invariant} is violated.", text)

    def test_premature_finish_receipt_before_storage_close(self):
        self.receipt("BeforeClose", 0)

    def test_collection_error_never_becomes_clean(self):
        self.receipt("NoCleanAfterError", 0, history=True)

    def test_finish_receipt_after_storage_close(self):
        self.receipt("AfterClose", 12)


if __name__ == "__main__":
    unittest.main()
