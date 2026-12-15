package p;

import java.util.List;
import java.util.Set;

/** Sixteen legal overloads of one method, rebuilt from the overload set on page 03. */
public class Overloads {
    void m() { }

    void m(int a) { }

    void m(Integer a) { }

    void m(int[] a) { }

    void m(int[][] a) { }

    void m(long a) { }

    void m(List<String> a) { }

    void m(Set<String> a) { }

    void m(p.a.Foo a) { }

    void m(p.b.Foo a) { }

    <T extends Number> void m(T a, T b) { }

    void m(Object a, Object b) { }

    void m(int a, String b) { }

    void m(String a, int b) { }

    void m(String... a) { }

    void m(char a) { }
}
