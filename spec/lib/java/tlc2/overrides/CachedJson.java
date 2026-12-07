package tlc2.overrides;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.Arrays;
import tlc2.value.IValue;
import tlc2.value.impl.StringValue;

/** One immutable NDJSON input per TLC JVM. */
public final class CachedJson {
    private static Path path;
    private static byte[] digest;
    private static IValue value;

    private static byte[] hash(Path file) throws IOException {
        try {
            MessageDigest sha = MessageDigest.getInstance("SHA-256");
            try (var stream = Files.newInputStream(file)) {
                byte[] buffer = new byte[65536];
                int count;
                while ((count = stream.read(buffer)) != -1) {
                    sha.update(buffer, 0, count);
                }
            }
            return sha.digest();
        } catch (NoSuchAlgorithmException impossible) {
            throw new IOException("SHA-256 unavailable", impossible);
        }
    }

    @TLAPlusOperator(identifier = "ndJsonDeserialize", module = "Json", warn = false)
    public static synchronized IValue read(StringValue file) throws IOException {
        Path current = Path.of(file.val.toString()).toAbsolutePath().normalize();
        if (value == null) {
            byte[] before = hash(current);
            IValue decoded = Json.ndDeserialize(file);
            if (!Arrays.equals(before, hash(current))) {
                throw new IOException("trace changed while loading");
            }
            path = current;
            digest = before;
            value = decoded;
        } else if (!path.equals(current)) {
            throw new IOException("one immutable trace per JVM required");
        }
        return value;
    }

    /** Called at the end of validation, before interpreting a TLC verdict. */
    public static synchronized void verifyUnchanged() throws IOException {
        if (path == null || !Arrays.equals(digest, hash(path))) {
            throw new IOException("trace missing or changed");
        }
    }
}
