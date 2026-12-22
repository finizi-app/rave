import { describe, expect, it } from "vitest";
import { renderWithIntl } from "@/test/intl";
import { PgpKeySourceNote } from "../PgpKeySourceNote";

describe("PgpKeySourceNote", () => {
  it("says the key came via WKD", () => {
    const { container } = renderWithIntl(<PgpKeySourceNote source="wkd" />);
    expect(container.textContent).toBe("· key via WKD");
  });

  it("says the key is the user's own", () => {
    const { container } = renderWithIntl(<PgpKeySourceNote source="own" />);
    expect(container.textContent).toBe("· your own key");
  });

  it("names the key server", () => {
    const { container } = renderWithIntl(<PgpKeySourceNote source="keys.openpgp.org" />);
    expect(container.textContent).toBe("· key from keys.openpgp.org");
  });

  it("in Swedish", () => {
    const { container } = renderWithIntl(<PgpKeySourceNote source="keys.mailvelope.com" />, { locale: "sv" });
    expect(container.textContent).toBe("· nyckel från keys.mailvelope.com");
  });

  it("nothing when the source is not known", () => {
    const { container } = renderWithIntl(<PgpKeySourceNote source={null} />);
    expect(container.textContent).toBe("");
  });
});
