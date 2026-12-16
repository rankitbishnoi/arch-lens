// The spec's articles example, written in the Java ID scheme of design page 02. The meaning
// layer (system, flows, ticket record) uses the generated `.arch` types; graph nodes, diff status
// and findings use the mockup-only stand-ins in ./types.

import type { FlowFile, SystemFile, TicketRecord } from "../types/arch";
import type { MockFinding, MockNode, MockView } from "./types";

const J = "java:com.acme.articles";
export const ID = {
  reader: "actor:reader",
  platform: "sys:articles-platform",
  idp: "ext:identity-provider",
  webApp: "sys:web-app",
  api: "sys:articles-api",
  auth: "sys:auth",
  redis: "infra:redis.cache",
  mongo: "infra:mongo.articles",
  pkgWeb: `${J}.web`,
  pkgArticles: J,
  pkgLegacy: `${J}.legacy`,
  pkgModel: `${J}.model`,
  controller: `${J}.web.ArticleController`,
  service: `${J}.ArticleService`,
  repository: `${J}.ArticleRepository`,
  cache: `${J}.ArticleCache`,
  feed: `${J}.legacy.ArticleFeed`,
  article: `${J}.model.Article`,
  summary: `${J}.model.ArticleSummary`,
  init: `${J}.ArticleService#<init>(ArticleRepository)`,
  fetchArticle: `${J}.ArticleService#fetchArticle(String)`,
  listLatest: `${J}.ArticleService#listLatest(int)`,
  sortResults: `${J}.ArticleService#sortResults(java.util.List)`,
  fetchLegacy: `${J}.ArticleService#fetchLegacy(String)`,
  summarize: `${J}.ArticleService#summarize(com.acme.articles.model.Article)`,
  getById: `${J}.web.ArticleController#getById(String)`,
  list: `${J}.web.ArticleController#list(int)`,
  findById: `${J}.ArticleRepository#findById(String)`,
  cacheGet: `${J}.ArticleCache#get(String)`,
  authFilter: "java:com.acme.auth.AuthFilter#doFilter(Request)",
} as const;

export const system: SystemFile = {
  actors: [{ id: ID.reader, label: "Reader" }],
  external: [{ id: ID.idp, label: "Identity provider" }],
  containers: [
    { id: ID.webApp, label: "web-app", kind: "frontend", paths: [] },
    { id: ID.api, label: "articles-api", kind: "service", paths: ["src/main/java/com/acme/articles/**"] },
    { id: ID.auth, label: "auth", kind: "module", paths: ["src/main/java/com/acme/auth/**"] },
  ],
  infra: [
    { id: ID.redis, label: "Redis cache", kind: "cache" },
    { id: ID.mongo, label: "articles (MongoDB)", kind: "database" },
  ],
  edges: [
    { from: ID.webApp, to: ID.api, relation: "uses" },
    { from: ID.api, to: ID.auth, relation: "uses" },
    { from: ID.api, to: ID.redis, relation: "reads" },
    { from: ID.api, to: ID.mongo, relation: "reads" },
  ],
};

export const flows: FlowFile = {
  flows: [
    {
      id: "api:GET:/articles/:id",
      type: "api",
      label: "GET /articles/:id",
      tickets: ["XAP-34"],
      steps: [
        { from: ID.authFilter, to: ID.getById, label: "authenticated req" },
        { from: ID.getById, to: ID.fetchArticle, label: "articleId" },
        { from: ID.fetchArticle, to: ID.cacheGet, label: "key: article:{id}" },
        { from: ID.fetchArticle, to: ID.findById, label: "cache miss" },
        { from: ID.findById, to: ID.mongo, label: "findOne" },
        { from: ID.fetchArticle, to: ID.redis, label: "TTL 300s" },
      ],
    },
    { id: "journey:read-article", type: "user_journey", label: "Read an article", steps: [] },
    { id: "event:article.published", type: "event", label: "article.published", steps: [] },
    { id: "cron:sitemap", type: "cron", label: "Rebuild the sitemap nightly", steps: [] },
  ],
};

export const tickets: TicketRecord[] = [
  {
    id: "XAP-34",
    kind: "ticket",
    title: "Cache article reads",
    branch: "feat/XAP-34-article-cache",
    status: "In Review",
    externalUrl: "https://tracker.example.com/browse/XAP-34",
    plan: {
      nodes: { add: [ID.cache, ID.cacheGet], modify: [ID.fetchArticle] },
      flows: { modify: ["api:GET:/articles/:id"] },
    },
  },
  {
    id: "XAP-31",
    kind: "ticket",
    title: "Drop the legacy feed",
    branch: "feat/XAP-31-drop-legacy-feed",
    status: "Done",
    plan: { nodes: { remove: [ID.feed, ID.fetchLegacy], modify: [ID.summary] } },
  },
];

/** The nodes each ticket touched in code (its commits), beside what it planned. */
export const ticketActual: Record<string, string[]> = {
  "XAP-34": [ID.fetchArticle, ID.sortResults, ID.service],
  "XAP-31": [ID.feed, ID.fetchLegacy, ID.summarize, ID.summary],
};

export const findings: Record<string, MockFinding[]> = {
  "XAP-34": [
    {
      kind: "planned-not-built",
      severity: "blocks",
      node: ID.cacheGet,
      text: "ArticleCache#get(String) is in the plan but not in the change.",
    },
    {
      kind: "built-not-planned",
      severity: "warns",
      node: ID.sortResults,
      text: "sortResults(List) was added but is not in the plan.",
    },
    {
      kind: "broken-flow-step",
      severity: "blocks",
      node: ID.cacheGet,
      text: "GET /articles/:id step 3 points at ArticleCache#get(String), which does not exist.",
    },
  ],
  "XAP-31": [],
};

const W = 208;
const H = 60;

function node(n: Omit<MockNode, "diff"> & Partial<Pick<MockNode, "diff">>): MockNode {
  return { diff: "existing", ...n };
}

const level0: MockView = {
  level: 0,
  path: [{ label: "System", level: 0 }],
  nodes: [
    node({ id: ID.reader, label: "Reader", kind: "actor", x: 0, y: 120 }),
    node({ id: ID.platform, label: "Articles platform", kind: "system", x: 320, y: 100, childChanges: 7 }),
    node({ id: ID.idp, label: "Identity provider", kind: "external", x: 660, y: 120 }),
  ],
  edges: [
    { id: "e0-1", from: ID.reader, to: ID.platform, kind: "uses", confidence: "resolved", diff: "existing", label: "reads articles" },
    { id: "e0-2", from: ID.platform, to: ID.idp, kind: "uses", confidence: "resolved", diff: "existing", label: "verifies tokens" },
  ],
};

const level1: MockView = {
  level: 1,
  path: [
    { label: "System", level: 0 },
    { label: "Articles platform", level: 1 },
  ],
  nodes: [
    node({ id: ID.webApp, label: "web-app", kind: "container", x: 0, y: 140 }),
    node({ id: ID.api, label: "articles-api", kind: "container", x: 320, y: 140, childChanges: 7 }),
    node({ id: ID.auth, label: "auth", kind: "container", x: 660, y: -60 }),
    node({ id: ID.redis, label: "Redis cache", kind: "infra", x: 660, y: 140 }),
    node({ id: ID.mongo, label: "articles (MongoDB)", kind: "infra", x: 660, y: 340 }),
  ],
  edges: [
    { id: "e1-1", from: ID.webApp, to: ID.api, kind: "uses", confidence: "resolved", diff: "existing", label: "GET /articles/:id" },
    { id: "e1-2", from: ID.api, to: ID.auth, kind: "uses", confidence: "resolved", diff: "existing", label: "verify token" },
    { id: "e1-3", from: ID.api, to: ID.redis, kind: "reads", confidence: "resolved", diff: "added", label: "cache" },
    { id: "e1-4", from: ID.api, to: ID.mongo, kind: "reads", confidence: "resolved", diff: "existing", label: "articles" },
  ],
};

const level2: MockView = {
  level: 2,
  path: [
    { label: "System", level: 0 },
    { label: "Articles platform", level: 1 },
    { label: "articles-api", level: 2 },
  ],
  nodes: [
    node({ id: ID.pkgWeb, label: "com.acme.articles.web", kind: "package", x: 0, y: 40, width: 256, height: 144 }),
    node({ id: ID.controller, label: "ArticleController", kind: "class", parent: ID.pkgWeb, x: 24, y: 60 }),
    node({ id: ID.pkgArticles, label: "com.acme.articles", kind: "package", x: 320, y: 0, width: 512, height: 240, childChanges: 4 }),
    node({ id: ID.service, label: "ArticleService", kind: "class", parent: ID.pkgArticles, x: 24, y: 60, diff: "modified", childChanges: 4 }),
    node({ id: ID.repository, label: "ArticleRepository", kind: "class", parent: ID.pkgArticles, x: 280, y: 156 }),
    node({ id: ID.cache, label: "ArticleCache", kind: "class", parent: ID.pkgArticles, x: 24, y: 156, diff: "added", planned: true }),
    node({ id: ID.pkgLegacy, label: "com.acme.articles.legacy", kind: "package", x: 0, y: 260, width: 256, height: 144, diff: "removed", childChanges: 1 }),
    node({ id: ID.feed, label: "ArticleFeed", kind: "class", parent: ID.pkgLegacy, x: 24, y: 60, diff: "removed" }),
    node({ id: ID.pkgModel, label: "com.acme.articles.model", kind: "package", x: 900, y: 0, width: 256, height: 240, childChanges: 1 }),
    node({ id: ID.article, label: "Article", kind: "class", parent: ID.pkgModel, x: 24, y: 60 }),
    node({ id: ID.summary, label: "ArticleSummary", kind: "class", parent: ID.pkgModel, x: 24, y: 156, diff: "renamed", renamedFrom: "ArticleDigest" }),
  ],
  edges: [
    { id: "e2-1", from: ID.controller, to: ID.service, kind: "calls", confidence: "resolved", diff: "existing" },
    { id: "e2-2", from: ID.service, to: ID.repository, kind: "calls", confidence: "resolved", diff: "existing" },
    { id: "e2-3", from: ID.service, to: ID.summary, kind: "calls", confidence: "guessed", diff: "existing" },
    { id: "e2-4", from: ID.service, to: ID.cache, kind: "calls", confidence: "resolved", diff: "added" },
    { id: "e2-5", from: ID.feed, to: ID.repository, kind: "calls", confidence: "resolved", diff: "removed" },
    { id: "e2-6", from: ID.service, to: ID.article, kind: "imports", confidence: "resolved", diff: "existing" },
  ],
};

const MW = 236;
const level3: MockView = {
  level: 3,
  path: [
    { label: "System", level: 0 },
    { label: "Articles platform", level: 1 },
    { label: "articles-api", level: 2 },
    { label: "ArticleService", level: 3 },
  ],
  nodes: [
    node({ id: ID.getById, label: "ArticleController#getById(String)", kind: "method", x: 0, y: 170 }),
    node({ id: ID.list, label: "ArticleController#list(int)", kind: "method", x: 0, y: 300 }),
    node({ id: ID.service, label: "com.acme.articles.ArticleService", kind: "class", x: 320, y: 0, width: 2 * MW + 96, height: 400, diff: "modified", childChanges: 4 }),
    node({ id: ID.init, label: "<init>(ArticleRepository)", kind: "method", parent: ID.service, x: 24, y: 60, file: "ArticleService.java", lines: [18, 22] }),
    node({ id: ID.fetchArticle, label: "fetchArticle(String)", kind: "method", parent: ID.service, x: 24, y: 170, diff: "modified", file: "ArticleService.java", lines: [24, 51], tests: ["ArticleServiceTest#returnsCachedArticle", "ArticleServiceTest#readsThroughOnMiss"] }),
    node({ id: ID.listLatest, label: "listLatest(int)", kind: "method", parent: ID.service, x: 24, y: 300, file: "ArticleService.java", lines: [53, 61] }),
    node({ id: ID.fetchLegacy, label: "fetchLegacy(String)", kind: "method", parent: ID.service, x: MW + 72, y: 60, diff: "removed", file: "ArticleService.java", lines: [72, 80] }),
    node({ id: ID.sortResults, label: "sortResults(List)", kind: "method", parent: ID.service, x: MW + 72, y: 240, diff: "added", file: "ArticleService.java", lines: [63, 70] }),
    node({ id: ID.summarize, label: "summarize(Article)", kind: "method", parent: ID.service, x: MW + 72, y: 320, diff: "renamed", renamedFrom: "digest(Article)", file: "ArticleService.java", lines: [82, 90] }),
    node({ id: ID.findById, label: "ArticleRepository#findById(String)", kind: "method", x: 980, y: 80 }),
    node({ id: ID.cacheGet, label: "ArticleCache#get(String)", kind: "method", x: 980, y: 190, diff: "added", planned: true }),
  ],
  edges: [
    { id: "e3-1", from: ID.getById, to: ID.fetchArticle, kind: "calls", confidence: "resolved", diff: "existing" },
    { id: "e3-2", from: ID.list, to: ID.listLatest, kind: "calls", confidence: "guessed", diff: "existing" },
    { id: "e3-3", from: ID.fetchArticle, to: ID.findById, kind: "calls", confidence: "resolved", diff: "existing" },
    { id: "e3-4", from: ID.fetchArticle, to: ID.cacheGet, kind: "calls", confidence: "guessed", diff: "added" },
    { id: "e3-5", from: ID.listLatest, to: ID.sortResults, kind: "calls", confidence: "resolved", diff: "added" },
    { id: "e3-6", from: ID.fetchArticle, to: ID.fetchLegacy, kind: "calls", confidence: "resolved", diff: "removed" },
    { id: "e3-7", from: ID.listLatest, to: ID.summarize, kind: "calls", confidence: "guessed", diff: "existing" },
  ],
};

export const levels: Record<0 | 1 | 2 | 3, MockView> = { 0: level0, 1: level1, 2: level2, 3: level3 };

/** Which node a double-click drills into, and the level it opens. */
export const drillTargets: Record<string, 1 | 2 | 3> = {
  [ID.platform]: 1,
  [ID.api]: 2,
  [ID.service]: 3,
};

/** The flow viewer's own layout for `GET /articles/:id`: only the flow's nodes. */
export const flowView: MockView = {
  level: 3,
  path: [
    { label: "Flows", level: 0 },
    { label: "GET /articles/:id", level: 1 },
  ],
  nodes: [
    node({ id: ID.authFilter, label: "AuthFilter#doFilter(Request)", kind: "method", x: 0, y: 160 }),
    node({ id: ID.getById, label: "ArticleController#getById(String)", kind: "method", x: 380, y: 160 }),
    node({ id: ID.fetchArticle, label: "ArticleService#fetchArticle(String)", kind: "method", x: 760, y: 160, diff: "modified" }),
    node({ id: ID.cacheGet, label: "ArticleCache#get(String)", kind: "method", x: 1180, y: 0 }),
    node({ id: ID.findById, label: "ArticleRepository#findById(String)", kind: "method", x: 1180, y: 160 }),
    node({ id: ID.redis, label: "Redis cache", kind: "infra", x: 1180, y: 320 }),
    node({ id: ID.mongo, label: "articles (MongoDB)", kind: "infra", x: 1560, y: 160 }),
  ],
  edges: [],
};

/** Neighbours outside the flow: drawn dimmed, so the flow stands out from its surroundings. */
export const flowContext: MockNode[] = [
  node({ id: ID.list, label: "ArticleController#list(int)", kind: "method", x: 380, y: 320 }),
  node({ id: ID.listLatest, label: "ArticleService#listLatest(int)", kind: "method", x: 760, y: 320 }),
];

/** Node IDs that do not exist at the compare ref: drawn as missing placeholders in a flow. */
export const missingNodes = new Set<string>([ID.cacheGet]);

export const NODE_SIZE = { width: W, height: H, methodWidth: MW } as const;

