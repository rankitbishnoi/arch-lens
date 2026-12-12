package com.acme.articles.service;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.acme.articles.model.Article;
import com.acme.articles.model.ArticleStatus;
import com.acme.articles.repository.InMemoryArticleRepository;
import org.junit.jupiter.api.Test;

class ArticleServiceTest {
    private ArticleService serviceWith(Article... articles) {
        InMemoryArticleRepository repository = new InMemoryArticleRepository();
        for (Article article : articles) {
            repository.save(article);
        }
        return new ArticleService(repository);
    }

    @Test
    void findsAnArticleBySlug() {
        ArticleService service = serviceWith(new Article(1, "hello", "Hello", ArticleStatus.DRAFT));
        assertEquals("Hello", service.find("hello").map(Article::title).orElse(null));
    }

    @Test
    void publishingMakesAnArticleVisible() {
        ArticleService service = serviceWith(new Article(1, "hello", "Hello", ArticleStatus.DRAFT));
        assertTrue(service.publish(1).map(a -> a.status().isVisible()).orElse(false));
    }

    @Test
    void listsArticlesByTitle() {
        ArticleService service = serviceWith(
                new Article(1, "b", "Bravo", ArticleStatus.DRAFT),
                new Article(2, "a", "Alpha", ArticleStatus.DRAFT));
        assertEquals("Alpha", service.listByTitle().get(0).title());
    }
}
