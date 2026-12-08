"""Pinned Java adapter contracts, run explicitly after CI tool provisioning."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from tools import compile_adapter, verify


class Adapter(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.tla = os.environ["TLA_JAR"]
        self.community = os.environ["COMMUNITY_JAR"]
        self.javac = os.environ.get("JAVAC", "javac")
        self.java = os.environ.get("JAVA", "java")

    def test_both_jar_hashes(self):
        verify(self.tla, self.community)
        bad = self.root / "bad.jar"
        bad.write_bytes(b"not a pinned jar")
        for tla, community in ((bad, self.community), (self.tla, bad)):
            with self.assertRaisesRegex(ValueError, "jar does not match"):
                verify(tla, community)

    def exercise(self, mode):
        classes = self.root / "classes"
        classpath = compile_adapter(self.tla, self.community, classes, self.javac)
        trace = self.root / "events.ndjson"
        trace.write_text('{"event":1}\n')
        source = self.root / "Probe.java"
        source.write_text('''
import java.nio.file.*;
import java.io.IOException;
import tlc2.overrides.CachedJson;
import tlc2.value.impl.StringValue;
public class Probe {
  public static void main(String[] args) throws Exception {
    var path = Path.of(args[0]);
    var value = CachedJson.read(new StringValue(args[0]));
    if (args[1].equals("clean")) {
      if (value != CachedJson.read(new StringValue(args[0]))) throw new AssertionError();
      CachedJson.verifyUnchanged();
      return;
    }
    try {
      if (args[1].equals("mutate")) {
        Files.writeString(path, "changed");
        CachedJson.verifyUnchanged();
      } else {
        CachedJson.read(new StringValue(args[0] + ".second"));
      }
    } catch (IOException expected) { return; }
    throw new AssertionError("refusal was removed");
  }
}
''')
        subprocess.run([self.javac, "-cp", classpath, "-d", str(classes), str(source)],
                       check=True, timeout=30)
        subprocess.run([self.java, "-Xmx2g", "-cp", classpath, "Probe", str(trace), mode],
                       check=True, timeout=30)

    def test_adapter_clean_compile(self):
        self.exercise("clean")

    def test_immutable_input(self):
        self.exercise("mutate")

    def test_second_path_refused(self):
        self.exercise("second")


if __name__ == "__main__":
    unittest.main()
