package org.junit.jupiter.api;

import java.util.Objects;

/** Just enough of JUnit 5's assertions for the fixture's tests to compile; never run. */
public final class Assertions {
    private Assertions() {}

    public static void assertEquals(Object expected, Object actual) {
        if (!Objects.equals(expected, actual)) {
            throw new AssertionError("expected " + expected + " but was " + actual);
        }
    }

    public static void assertTrue(boolean condition) {
        if (!condition) {
            throw new AssertionError("expected true");
        }
    }
}
