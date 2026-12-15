package p;

/** Annotation types, enums with constant bodies, interfaces and records. */
public class Kinds {
    @interface Audited {
        String value() default "x";

        int[] levels();
    }

    enum Op {
        ADD {
            @Override
            int apply(int a, int b) {
                return a + b;
            }
        },
        SUB {
            @Override
            int apply(int a, int b) {
                return a - b;
            }
        };

        Op() { }

        abstract int apply(int a, int b);
    }

    interface Api {
        void call();

        default void twice() {
            call();
            call();
        }

        class Helper { }
    }

    record Range(int lo, int hi) {
        Range {
            if (lo > hi) {
                throw new IllegalArgumentException();
            }
        }

        Range(int only) {
            this(only, only);
        }

        public int lo() {
            return lo;
        }
    }
}
