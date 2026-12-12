package com.acme.articles.model;

/** Where an article is in its life. */
public enum ArticleStatus {
    DRAFT,
    PUBLISHED,
    ARCHIVED;

    public boolean isVisible() {
        return this == PUBLISHED;
    }
}
