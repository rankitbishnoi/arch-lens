package p;

import java.util.function.Supplier;

/** Local types in every place javac numbers them, including places where they are not nodes. */
public class Locals {
    static {
        class Local { }
        new Local();
    }

    Supplier<Object> field = () -> {
        class Local { }
        return new Local();
    };

    Object fromSwitch = switch (Integer.parseInt("1")) {
        case 1 -> {
            class Switched { }
            yield new Switched();
        }
        default -> null;
    };

    void first() {
        class Local { }
        new Local();
        record Point(int x) { }
        new Point(1);
        Runnable r = new Runnable() {
            @Override
            public void run() {
                class Local { }
                new Local();
            }
        };
        r.run();
    }

    void second() {
        Runnable r = () -> {
            class Local { }
            new Local();
        };
        r.run();
        class Local {
            void inner() {
                class Deeper { }
                new Deeper();
            }
        }
        new Local().inner();
        interface Shape { }
        enum Kind { ROUND }
        Shape s = null;
        System.out.println(s == null ? Kind.ROUND : Kind.ROUND);
    }

    static <R> R apply(Supplier<R> s) {
        return s.get();
    }

    static void apply(Runnable r) {
        r.run();
    }

    void passed() {
        apply(() -> {
            class Visitor { }
            return new Visitor();
        });
        class Visitor { }
        new Visitor();
    }

    class Member {
        void method() {
            class Local { }
            new Local();
        }
    }
}
