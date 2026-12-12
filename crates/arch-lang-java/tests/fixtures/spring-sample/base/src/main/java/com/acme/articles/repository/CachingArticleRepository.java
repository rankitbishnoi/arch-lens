package com.acme.articles.repository;

import com.acme.articles.model.Article;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Optional;

/** Wraps another repository and answers repeated lookups by id from memory for a while. */
public class CachingArticleRepository implements ArticleRepository {
    private static final long FRESH_FOR_READS = 100;

    private final ArticleRepository delegate;
    private final Map<Long, Entry> cache = new HashMap<>();
    private long reads;

    public CachingArticleRepository(ArticleRepository delegate) {
        this.delegate = delegate;
    }

    @Override
    public Optional<Article> findById(long id) {
        reads++;
        Entry entry = cache.get(id);
        if (entry != null && entry.isFresh(reads)) {
            return Optional.of(entry.article);
        }
        Optional<Article> found = delegate.findById(id);
        found.ifPresent(article -> cache.put(id, new Entry(article)));
        return found;
    }

    @Override
    public Optional<Article> findBySlug(String slug) {
        return delegate.findBySlug(slug);
    }

    @Override
    public List<Article> findAll() {
        return delegate.findAll();
    }

    @Override
    public Article save(Article article) {
        cache.remove(article.id());
        return delegate.save(article);
    }

    /** A cached article and the read count when it was stored. */
    class Entry {
        private final Article article;
        private final long storedAt;

        Entry(Article article) {
            this.article = article;
            this.storedAt = reads;
        }

        boolean isFresh(long now) {
            return now - storedAt < FRESH_FOR_READS;
        }
    }
}
