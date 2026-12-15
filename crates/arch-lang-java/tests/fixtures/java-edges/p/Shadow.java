package p;

import java.util.List;
import java.util.Map.Entry;

/** How a parameter type's name resolves: the nearest declaration in lexical scope wins. */
public class Shadow<T> {
    class Entry { }

    class T { }

    void own(Entry e) { }

    void imported(java.util.Map.Entry<String, String> e) { }

    void memberBeatsVar(T t) { }

    <T> void methodVarBeatsMember(T t) { }

    static class Map {
        static class Entry { }
    }

    void firstSegment(Map.Entry e) { }

    static class Bound<B extends Bound.Inner> {
        static class Inner { }

        void b(B x) { }
    }

    record Rec<X extends Comparable<X>>(X x, Part p) {
        static class Part { }

        Rec { }
    }

    static class Base {
        static class Inherited { }
    }

    static class Sub extends Base {
        void i(Inherited x) { }
    }

    void locals() {
        class Early {
            void use(List<String> l) { }
        }
        class List { }
        class Late {
            void use(List l) { }
        }
        new Early().use(null);
        new Late().use(null);
    }
}
