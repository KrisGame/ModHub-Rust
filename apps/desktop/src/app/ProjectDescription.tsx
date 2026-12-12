import { createElement, useMemo, useState } from "react";
import type { ReactNode } from "react";
import Markdown from "react-markdown";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import { openProjectLink } from "../shared/ipc/project";
import type { AppError } from "../shared/ipc/app-error";

export function ProjectLink({
  url,
  children,
}: {
  url: string;
  children: ReactNode;
}) {
  const t = useTranslate();
  const [error, setError] = useState<AppError>();
  if (!url.startsWith("https://")) return <>{children}</>;
  return (
    <>
      <button
        type="button"
        className="project-link"
        onClick={async () => {
          const result = await openProjectLink(url);
          setError(result.ok ? undefined : result.error);
        }}
      >
        {children}
      </button>
      {error && <span role="alert"> {t(error.message_key)}</span>}
    </>
  );
}

const htmlTags = new Set([
  "p",
  "div",
  "span",
  "ol",
  "ul",
  "li",
  "strong",
  "b",
  "em",
  "i",
  "s",
  "blockquote",
  "pre",
  "code",
  "br",
  "hr",
  "h3",
  "h4",
  "h5",
  "h6",
  "table",
  "thead",
  "tbody",
  "tr",
  "th",
  "td",
  "dl",
  "dt",
  "dd",
]);
const discardedTags = new Set([
  "script",
  "style",
  "iframe",
  "object",
  "embed",
  "template",
  "form",
  "noscript",
]);

function renderHtml(text: string) {
  // Template contents are inert. Only React-created allowlisted elements reach the DOM.
  const template = document.createElement("template");
  template.innerHTML = text;
  function render(node: Node, key: number, depth: number): ReactNode {
    if (node.nodeType === Node.TEXT_NODE) return node.textContent;
    if (
      !(node instanceof Element) ||
      depth >= 64 ||
      node.namespaceURI !== "http://www.w3.org/1999/xhtml" ||
      discardedTags.has(node.localName)
    )
      return null;
    const children = Array.from(node.childNodes, (child, index) =>
      render(child, index, depth + 1),
    );
    if (node.localName === "a") {
      return (
        <ProjectLink key={key} url={node.getAttribute("href") ?? ""}>
          {children}
        </ProjectLink>
      );
    }
    const tag = ["h1", "h2"].includes(node.localName) ? "h3" : node.localName;
    if (!htmlTags.has(tag)) return <span key={key}>{children}</span>;
    if (tag === "br" || tag === "hr") return createElement(tag, { key });
    return createElement(tag, { key }, children);
  }
  return Array.from(template.content.childNodes, (node, key) =>
    render(node, key, 0),
  );
}

export function ProjectDescription({
  text,
  html = false,
}: {
  text: string | null;
  html?: boolean;
}) {
  const t = useTranslate();
  const content = useMemo(
    () => (html && text ? renderHtml(text) : null),
    [html, text],
  );
  if (html && content?.length)
    return <div className="project-description">{content}</div>;
  if (!text?.trim()) return <p>{t("projectNoDescription")}</p>;
  return (
    <div className="project-description">
      <Markdown
        skipHtml
        allowedElements={[
          "p",
          "a",
          "ol",
          "ul",
          "li",
          "strong",
          "em",
          "blockquote",
          "pre",
          "code",
          "br",
          "hr",
          "h1",
          "h2",
          "h3",
          "h4",
          "h5",
          "h6",
        ]}
        components={{
          a: ({ href, children }) =>
            href && children ? (
              <ProjectLink url={href}>{children}</ProjectLink>
            ) : (
              <>{children}</>
            ),
          h1: ({ children }) => <h3>{children}</h3>,
          h2: ({ children }) => <h3>{children}</h3>,
        }}
      >
        {text}
      </Markdown>
    </div>
  );
}
