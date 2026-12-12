package com.acme.articles;

import com.acme.articles.model.Article;
import com.acme.articles.model.ArticleStatus;
import com.acme.articles.repository.CachingArticleRepository;
import com.acme.articles.repository.InMemoryArticleRepository;
import com.acme.articles.service.ArticleService;
import com.acme.articles.web.ArticleController;

/** Wires the controller, service and repositories by hand, the way a container would. */
public class Application {
    public static void main(String[] args) {
        InMemoryArticleRepository store = new InMemoryArticleRepository();
        store.save(new Article(1, "hello-world", "Hello, world", ArticleStatus.DRAFT));
        ArticleService service = new ArticleService(new CachingArticleRepository(store));
        ArticleController controller = new ArticleController(service);
        controller.publish(1);
        System.out.println(controller.get(1));
    }
}
