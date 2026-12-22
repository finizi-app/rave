import { describe, expect, it } from "vitest";
import { encryptionRecipients } from "../recipients";

describe("encryptionRecipients", () => {
  it("looks up bare addresses, shows names, keeps quoted commas together", () => {
    expect(
      encryptionRecipients(['"Svensson, Bob" <bob@example.com>, Carol <carol@example.com>', "", "dave@example.com"], []),
    ).toEqual([
      { address: "bob@example.com", label: "Svensson, Bob <bob@example.com>" },
      { address: "carol@example.com", label: "Carol <carol@example.com>" },
      { address: "dave@example.com", label: "dave@example.com" },
    ]);
  });

  it("takes each address once, case ignored, and leaves out the user's own", () => {
    expect(
      encryptionRecipients(
        ["Bob <bob@example.com>, Alice Example <Alice@Example.com>", "BOB@example.com", "bob@EXAMPLE.com, alice@example.com"],
        ["alice@example.com"],
      ),
    ).toEqual([{ address: "bob@example.com", label: "Bob <bob@example.com>" }]);
  });
});
