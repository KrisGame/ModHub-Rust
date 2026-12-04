import { useState } from "react";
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

export function ProjectDescription({ text }: { text: string | null }) {
  const t = useTranslate();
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
            href ? (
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
