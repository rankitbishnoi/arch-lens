package com.acme.articles.repository;

import com.acme.articles.model.Article;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;

/** Keeps articles in memory, in the order they were first saved. */
public class InMemoryArticleRepository implements ArticleRepository {
    private final Map<Long, Article> articles = new LinkedHashMap<>();

    @Override
    public Optional<Article> findById(long id) {
        return Optional.ofNullable(articles.get(id));
    }

    @Override
    public Optional<Article> findBySlug(String slug) {
        return articles.values().stream()
                .filter(article -> article.slug().equals(slug))
                .findFirst();
    }

    @Override
    public List<Article> findAll() {
        return new ArrayList<>(articles.values());
    }

    @Override
    public Article save(Article article) {
        articles.put(article.id(), article);
        return article;
    }
}
