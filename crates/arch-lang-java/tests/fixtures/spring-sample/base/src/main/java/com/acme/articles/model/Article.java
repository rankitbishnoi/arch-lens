package com.acme.articles.model;

/** An article as the service sees it. */
public record Article(long id, String slug, String title, ArticleStatus status) {
    public Article withStatus(ArticleStatus newStatus) {
        return new Article(id, slug, title, newStatus);
    }
}
