package com.acme.articles.service;

import com.acme.articles.model.Article;
import com.acme.articles.model.ArticleStatus;
import com.acme.articles.repository.ArticleRepository;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.Optional;

/** Finds, lists and publishes articles. */
public class ArticleService {
    private final ArticleRepository repository;

    public ArticleService(ArticleRepository repository) {
        this.repository = repository;
    }

    public Optional<Article> find(long id) {
        return repository.findById(id);
    }

    public Optional<Article> find(String slug) {
        return repository.findBySlug(normalise(slug));
    }

    public Optional<Article> publish(long id) {
        return repository.findById(id)
                .map(article -> repository.save(article.withStatus(ArticleStatus.PUBLISHED)));
    }

    public List<Article> tagged(String... tags) {
        return tagged(List.of(tags));
    }

    public List<Article> tagged(List<String> tags) {
        List<Article> result = new ArrayList<>();
        for (Article article : repository.findAll()) {
            for (String tag : tags) {
                if (article.title().contains(tag)) {
                    result.add(article);
                    break;
                }
            }
        }
        return result;
    }

    public <T extends Article> T newer(T first, T second) {
        return first.id() >= second.id() ? first : second;
    }

    public List<Article> listByTitle() {
        List<Article> all = repository.findAll();
        all.sort(new Comparator<Article>() {
            @Override
            public int compare(Article left, Article right) {
                return left.title().compareTo(right.title());
            }
        });
        return all;
    }

    private static String normalise(String slug) {
        return slug.trim().toLowerCase(Locale.ROOT);
    }
}
