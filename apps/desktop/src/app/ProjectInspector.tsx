import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";

export function ProjectInspector({
  children,
  onClose,
}: {
  children: ReactNode;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const [full, setFull] = useState(false);
  const t = useTranslate();
  useLayoutEffect(() => {
    const panel = ref.current!;
    const media = window.matchMedia("(max-width: 1249px)");
    function display() {
      const scroll = panel.scrollTop;
      panel.close();
      if (full || media.matches) panel.showModal();
      else panel.show();
      panel.scrollTop = scroll;
    }
    display();
    media.addEventListener("change", display);
    return () => {
      media.removeEventListener("change", display);
      panel.close();
    };
  }, [full]);
  return (
    <dialog
      className="discovery-inspector ui-glass"
      ref={ref}
      data-full={full}
      aria-label={t("discoveryInspector")}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape" && !event.defaultPrevented) {
          event.preventDefault();
          onClose();
        }
      }}
    >
      <div className="inspector-tools">
        <strong>{t("discoveryInspector")}</strong>
        <button onClick={() => setFull(!full)}>
          {t(full ? "discoveryCollapse" : "discoveryFull")}
        </button>
        <button
          aria-label={t("projectBack")}
          title={t("projectBack")}
          onClick={onClose}
        >
          ×
        </button>
      </div>
      {children}
    </dialog>
  );
}
