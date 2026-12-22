import { afterEach, vi } from "vitest";
import { resetI18nForTests } from "@/lib/i18n/runtime";
import { refreshLayout } from "@/lib/layout";
import { cancelAllConfirms } from "@/components/shared/confirmStore";

// (No window in a test that runs with the node environment, e.g. the service worker.)
if (typeof window !== "undefined" && !window.matchMedia) {
  Object.defineProperty(window, "matchMedia", {
    writable: true,
    value: (query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }),
  });
}

// Every render/renderHook gets the translations provider (English), around
// the test's own wrapper if it has one. See test/intl.tsx for other languages.
vi.mock("@testing-library/react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@testing-library/react")>();
  const { withIntl } = await import("./IntlTestProvider");
  type Opts = { wrapper?: Parameters<typeof withIntl>[0] } | undefined;
  const wrap = <O extends Opts>(options: O) => ({ ...options, wrapper: withIntl(options?.wrapper) });
  return {
    ...actual,
    render: ((ui: Parameters<typeof actual.render>[0], options?: Parameters<typeof actual.render>[1]) =>
      actual.render(ui, wrap(options as Opts) as Parameters<typeof actual.render>[1])) as typeof actual.render,
    renderHook: ((cb: Parameters<typeof actual.renderHook>[0], options?: Parameters<typeof actual.renderHook>[1]) =>
      actual.renderHook(cb, wrap(options as Opts) as Parameters<typeof actual.renderHook>[1])) as typeof actual.renderHook,
  };
});

afterEach(() => {
  resetI18nForTests("en");
  // A question a test left open would otherwise show in the next one.
  cancelAllConfirms();
  // The layout (lib/layout) outlives a test: take it again from the matchMedia
  // the test's own afterEach put back (those run first), as a resize would.
  if (typeof window !== "undefined") refreshLayout();
});
