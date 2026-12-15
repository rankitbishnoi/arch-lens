package p;

import java.io.*;
import java.lang.Thread.State;
import java.lang.reflect.Method;
import java.util.List;
import java.util.Map;
import java.util.Map.Entry;
import p.Other;
import static java.util.Map.entry;

/** Rule D's parts, one method each. */
public class Names<T extends Number, C extends Comparable<C>> {
    class Box { }

    void member(Box b) { }

    void typeVar(T t) { }

    void selfBound(C c) { }

    <U extends T> void chain(U u) { }

    <V> void unbounded(V v, V[] vs) { }

    <W extends List<String> & Runnable> void intersection(W w) { }

    void imported(List<String> l, Map.Entry<String, String> e, Entry<String, String> f) { }

    void qualified(java.util.List<String> l) { }

    void redundant(Method m, State s, Other o) { }

    void wildcard(File f) { }

    void arrays(int[] a, int b[], String... c) { }

    void receiver(Names<T, C> this, @Deprecated final int x) { }

    void comments(/* a */ int /* b */ x) { }

    Object useEntry() {
        return entry("k", "v");
    }
}
