import { useEffect, useState, type ComponentType, type ReactNode } from "react";
import { I18nProvider } from "@/components/I18nProvider";
import { useConfirmStore } from "@/components/shared/confirmStore";

/**
 * The app's ConfirmDialogHost, loaded once a test asks a question: imported up
 * front it would load radix-ui and framer-motion before a test's own mocks of
 * them are set up.
 */
function TestConfirmDialogHost() {
  const asked = useConfirmStore((s) => s.queue.length > 0);
  const [Host, setHost] = useState<ComponentType | null>(null);
  useEffect(() => {
    if (!asked || Host) return;
    let live = true;
    void import("@/components/shared/ConfirmDialog").then((m) => live && setHost(() => m.ConfirmDialogHost));
    return () => {
      live = false;
    };
  }, [asked, Host]);
  return Host ? <Host /> : null;
}

/**
 * The app's I18nProvider, wrapped around a test's own wrapper (if any).
 * setup.ts makes every render/renderHook use it, so components that call
 * useTranslations work in tests without changes; the language is English
 * unless a test switches it (renderWithIntl in test/intl.tsx). Like the app's
 * root it also shows the questions asked with confirmDialog (test/confirm.ts
 * answers them).
 */
export function withIntl(Inner?: ComponentType<{ children: ReactNode }>) {
  return function IntlTestWrapper({ children }: { children: ReactNode }) {
    return (
      <I18nProvider>
        {Inner ? <Inner>{children}</Inner> : children}
        <TestConfirmDialogHost />
      </I18nProvider>
    );
  };
}
