package com.acme.articles.web;

import com.acme.articles.model.Article;
import com.acme.articles.service.ArticleService;

/** The entry points a web layer would route to. */
public class ArticleController {
    private final ArticleService service;

    public ArticleController(ArticleService service) {
        this.service = service;
    }

    public String get(long id) {
        return service.find(id).map(Article::title).orElse("not found");
    }

    public String getBySlug(String slug) {
        return service.find(slug).map(Article::title).orElse("not found");
    }

    public boolean publish(long id) {
        return service.publish(id).isPresent();
    }
}
