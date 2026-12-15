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
        /** Whether a cached article answers a lookup by id. */
        class Lookup {
            boolean matches(Article article) {
                return article.id() == id;
            }
        }
        Entry entry = cache.get(id);
        if (entry != null && entry.isFresh(reads) && new Lookup().matches(entry.article)) {
            return Optional.of(entry.article);
        }
        Optional<Article> found = delegate.findById(id);
        found.ifPresent(article -> cache.put(id, new Entry(article)));
        return found;
    }

    @Override
    public Optional<Article> findBySlug(String slug) {
        /** Whether a cached article answers a lookup by slug. */
        class Lookup {
            boolean matches(String wanted) {
                return wanted.equals(slug);
            }
        }
        Lookup lookup = new Lookup();
        for (Entry entry : cache.values()) {
            if (entry.isFresh(reads) && lookup.matches(entry.article.slug())) {
                return Optional.of(entry.article);
            }
        }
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
            /** How many reads ago the entry was stored. */
            class Age {
                long of(long at) {
                    return at - storedAt;
                }
            }
            return new Age().of(now) < FRESH_FOR_READS;
        }
    }
}
