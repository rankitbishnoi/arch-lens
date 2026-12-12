package com.acme.articles.repository;

import com.acme.articles.model.Article;
import java.util.List;
import java.util.Optional;

/** Where articles are stored. */
public interface ArticleRepository {
    Optional<Article> findById(long id);

    Optional<Article> findBySlug(String slug);

    List<Article> findAll();

    Article save(Article article);
}
