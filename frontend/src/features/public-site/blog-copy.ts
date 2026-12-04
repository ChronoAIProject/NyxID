import type { BlogLocale } from "./blog-types";

interface BlogCopy {
  label: string;
  title: string;
  description: string;
  empty: string;
  allArticles: string;
  community: string;
}

/** Public copy follows the canonical route locale, independently of Studio language. */
export const blogCopy: Record<BlogLocale, BlogCopy> = {
  en: {
    label: "Blog",
    title: "Guides, stories & updates",
    description: "Practical ideas for putting AI to work, safely.",
    empty: "Articles are awaiting editorial review. Approved articles will be published here.",
    allArticles: "All articles",
    community: "Discord",
  },
  zh: {
    label: "博客",
    title: "指南、故事与更新",
    description: "让 AI 安全落地的实用思路。",
    empty: "文章正在等待内容审核，审核通过后将在这里发布。",
    allArticles: "全部文章",
    community: "Discord",
  },
};
