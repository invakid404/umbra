package tlc2.overrides;

/** Register only the cached Json operator, never unrelated community overrides. */
public final class TLCOverrides implements ITLCOverrides {
    public Class<?>[] get() {
        return new Class<?>[] { CachedJson.class };
    }
}
