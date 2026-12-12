package com.acme.articles.web;

import static org.junit.jupiter.api.Assertions.assertEquals;

import com.acme.articles.model.Article;
import com.acme.articles.model.ArticleStatus;
import com.acme.articles.repository.InMemoryArticleRepository;
import com.acme.articles.service.ArticleService;
import org.junit.jupiter.api.Test;

class ArticleControllerTest {
    @Test
    void returnsTheTitleById() {
        InMemoryArticleRepository repository = new InMemoryArticleRepository();
        repository.save(new Article(7, "seven", "Seven", ArticleStatus.PUBLISHED));
        ArticleController controller = new ArticleController(new ArticleService(repository));
        assertEquals("Seven", controller.get(7));
    }

    @Test
    void reportsAMissingArticle() {
        ArticleController controller =
                new ArticleController(new ArticleService(new InMemoryArticleRepository()));
        assertEquals("not found", controller.getBySlug("missing"));
    }
}
