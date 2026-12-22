"use client";

import { useAuthStore } from "@/stores/useAuthStore";
import { useUiStore } from "@/stores/useUiStore";
import { DemoLockedMenuItem } from "@/components/shared/DemoLocked";
import { cn } from "@/lib/utils";
import { Plus, ChevronRight, LogOut, X, Check } from "lucide-react";
import { useState, useEffect, useRef, useMemo } from "react";
import { createPortal } from "react-dom";
import { AnimatePresence } from "framer-motion";
import { toast } from "sonner";
import { useQueryClient } from "@tanstack/react-query";
import { apiDelete, apiPost } from "@/lib/api";
import { useRouter } from "next/navigation";
import { AddAccountModal } from "./AddAccountModal";
import { createScaleFadeVariants } from "@/lib/motion/variants";
import { AnimatedDiv } from "@/lib/motion/AnimatedDiv";
import { pushEndpointHeader, unsubscribeThisBrowser } from "@/lib/pushSignOut";
import { dropCache } from "@/lib/persistCache";
import { clearLocalCache } from "@/lib/clearLocalCache";
import { useTranslations } from "@/lib/i18n";
import { useServerCapability } from "@/hooks/usePgp";

/** `openUp`: the menu grows upwards from the button's bottom (the button sits at the bottom of a column, as in Settings). */
export function AccountSwitcher({ openUp = false }: { openUp?: boolean } = {}) {
  // The public demo has one shared account: signing in to others is shown
  // disabled with why.
  const demo = useServerCapability("demo", false);
  const t = useTranslations("accounts");
  const accounts = useAuthStore((s) => s.accounts);
  const activeAccountId = useAuthStore((s) => s.activeAccountId);
  const setActiveAccount = useAuthStore((s) => s.setActiveAccount);
  const removeAccount = useAuthStore((s) => s.removeAccount);
  const setAccounts = useAuthStore((s) => s.setAccounts);
  const queryClient = useQueryClient();
  const router = useRouter();
  const [showAddModal, setShowAddModal] = useState(false);
  const [isOpen, setIsOpen] = useState(false);
  const [loggingOut, setLoggingOut] = useState<string | null>(null);
  const [isSwitching, setIsSwitching] = useState(false);
  const [dropdownPosition, setDropdownPosition] = useState<{ top?: number; bottom?: number; left: number }>({ top: 0, left: 0 });
  const buttonRef = useRef<HTMLButtonElement>(null);
  const dropdownRef = useRef<HTMLDivElement>(null);
  const effectiveAnimationMode = useUiStore((s) => s.effectiveAnimationMode);
  const dropdownMotionProps = useMemo(() => createScaleFadeVariants(effectiveAnimationMode), [effectiveAnimationMode]);
  const canPortal = typeof document !== "undefined";

  useEffect(() => {
    function handleClickOutside(event: MouseEvent) {
      if (
        dropdownRef.current &&
        !dropdownRef.current.contains(event.target as Node) &&
        buttonRef.current &&
        !buttonRef.current.contains(event.target as Node)
      ) {
        setIsOpen(false);
      }
    }
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  useEffect(() => {
    if (isOpen && buttonRef.current) {
      const rect = buttonRef.current.getBoundingClientRect();
      const POPUP_WIDTH = 288; // w-72
      const left = Math.max(
        8,
        Math.min(rect.right + 16, window.innerWidth - POPUP_WIDTH - 8),
      );
      setDropdownPosition(openUp ? { bottom: window.innerHeight - rect.bottom, left } : { top: rect.top, left });
    }
  }, [isOpen, openUp]);

  // With a single account there is nothing to switch between; adding one and
  // signing out are under Settings → Account.
  if (accounts.length <= 1) {
    return null;
  }

  const activeAccount = accounts.find((a) => a.id === activeAccountId);

  const handleSwitchAccount = async (accountId: string) => {
    if (accountId === activeAccountId) {
      setIsOpen(false);
      return;
    }

    setIsSwitching(true);
    setIsOpen(false);

    await new Promise((r) => setTimeout(r, 150));

    setActiveAccount(accountId);
    queryClient.clear();

    await new Promise((r) => setTimeout(r, 100));
    setIsSwitching(false);
  };

  const handleLogoutAccount = async (accountId: string, e: React.MouseEvent) => {
    e.stopPropagation();
    setLoggingOut(accountId);
    try {
      await apiDelete(`/auth/accounts/${accountId}`, undefined, await pushEndpointHeader());
      removeAccount(accountId);
      if (accounts.length <= 1) {
        await clearLocalCache();
      }
      if (accountId === activeAccountId) {
        queryClient.clear();
      }
    } catch (err) {
      console.error("Failed to logout account:", err);
    } finally {
      await dropCache(accountId);
      setLoggingOut(null);
    }
  };

  const handleLogoutAll = async () => {
    setLoggingOut("all");
    try {
      await apiPost("/auth/logout", {}, await pushEndpointHeader());
    } catch (err) {
      console.error("Failed to logout all accounts:", err);
      toast.error(t("signOutServerUnreachable"));
    }
    try {
      await unsubscribeThisBrowser();
    } catch {
      // Local caches are cleared as far as the browser allows.
    }
    setAccounts([]);
    queryClient.clear();
    router.push("/?signed_out=1");
    setLoggingOut(null);
  };

  return (
    <>
      {isSwitching && (
        <div className="fixed inset-0 bg-background z-[100] flex items-center justify-center">
          <div className="flex flex-col items-center gap-3">
            <div className="size-8 border-2 border-primary border-t-transparent rounded-full animate-spin" />
            <span className="text-sm text-muted-foreground">Switching account...</span>
          </div>
        </div>
      )}

      <div>
        <button
          ref={buttonRef}
          type="button"
          onClick={() => setIsOpen(!isOpen)}
          className={cn(
            "w-full flex items-center gap-2 px-2 py-1.5 rounded-md text-left text-sm transition-colors",
            "bg-primary/10 text-primary",
            "hover:bg-primary/15"
          )}
        >
          <div className="size-6 rounded-full bg-muted flex items-center justify-center text-xs font-medium shrink-0">
            {activeAccount?.email[0]?.toUpperCase() ?? "?"}
          </div>
          <div className="flex-1 min-w-0">
            <div className="truncate">{activeAccount?.email}</div>
            <div className="text-xs text-muted-foreground truncate">
              {activeAccount?.imapHost}
            </div>
          </div>
          <ChevronRight
            className={cn(
              "size-4 shrink-0 transition-transform",
              isOpen && "rotate-90"
            )}
          />
        </button>

        {canPortal &&
          createPortal(
            <AnimatePresence>
              {isOpen ? (
                <AnimatedDiv
                  ref={dropdownRef}
                  data-testid="account-switcher-dropdown-transition"
                  variants={dropdownMotionProps}
                  initial="initial"
                  animate="animate"
                  exit="exit"
                  className="fixed w-72 bg-popover border border-border rounded-lg shadow-xl z-50 overflow-hidden"
                  style={{
                    top: dropdownPosition.top,
                    bottom: dropdownPosition.bottom,
                    left: dropdownPosition.left,
                  }}
                >
              <div className="py-1">
                {accounts.map((account) => {
                  const isActive = account.id === activeAccountId;
                  const isLoggingOut = loggingOut === account.id;

                  return (
                    <div
                      key={account.id}
                      role="button"
                      tabIndex={0}
                      className={cn(
                        "w-full flex items-center gap-3 px-3 py-2.5 cursor-pointer transition-colors",
                        "hover:bg-accent focus:bg-accent focus:outline-none",
                        isActive && "bg-accent/50"
                      )}
                      onClick={() => handleSwitchAccount(account.id)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          handleSwitchAccount(account.id);
                        }
                      }}
                    >
                      <div className={cn(
                        "size-8 rounded-full flex items-center justify-center text-sm font-medium shrink-0",
                        isActive ? "bg-primary text-primary-foreground" : "bg-muted"
                      )}>
                        {account.email[0]?.toUpperCase() ?? "?"}
                      </div>
                      <div className="flex-1 min-w-0">
                        <div className={cn(
                          "truncate text-sm font-medium",
                          isActive ? "text-foreground" : "text-foreground/80"
                        )}>
                          {account.email}
                        </div>
                        <div className="text-xs text-muted-foreground truncate">
                          {account.imapHost}
                        </div>
                      </div>
                      <div className="shrink-0 w-8 flex items-center justify-center">
                        {isActive && (
                          <Check className="size-4 text-primary" />
                        )}
                        {!isActive && (
                          <button
                            type="button"
                            onClick={(e) => handleLogoutAccount(account.id, e)}
                            disabled={isLoggingOut}
                            className={cn(
                              "p-1.5 rounded-md hover:bg-destructive/10 text-muted-foreground hover:text-destructive transition-colors",
                              isLoggingOut && "opacity-50 cursor-not-allowed"
                            )}
                            title={t("signOutAccount")}
                          >
                            <X className="size-4" />
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>

              <div className="border-t border-border">
                {demo && (
                  <DemoLockedMenuItem
                    reason="lockedSignIn"
                    icon={
                      <div className="size-8 rounded-full bg-muted flex items-center justify-center shrink-0">
                        <Plus className="size-4" />
                      </div>
                    }
                    className="gap-3 py-2.5 text-muted-foreground"
                  >
                    <span className="font-medium">{t("addAccount")}</span>
                  </DemoLockedMenuItem>
                )}
                {!demo && <button
                  type="button"
                  onClick={() => {
                    setIsOpen(false);
                    setShowAddModal(true);
                  }}
                  className="w-full flex items-center gap-3 px-3 py-2.5 text-left text-sm text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                >
                  <div className="size-8 rounded-full bg-muted flex items-center justify-center shrink-0">
                    <Plus className="size-4" />
                  </div>
                  <span className="font-medium">{t("addAccount")}</span>
                </button>}

                {accounts.length > 0 && (
                  <button
                    type="button"
                    onClick={handleLogoutAll}
                    disabled={loggingOut === "all"}
                    className={cn(
                      "w-full flex items-center gap-3 px-3 py-2.5 text-left text-sm text-muted-foreground hover:bg-accent hover:text-foreground transition-colors",
                      loggingOut === "all" && "opacity-50 cursor-not-allowed"
                    )}
                  >
                    <div className="size-8 rounded-full bg-muted flex items-center justify-center shrink-0">
                      <LogOut className="size-4" />
                    </div>
                    <span className="font-medium">
                      {accounts.length > 1 ? t("signOutAll") : t("signOut")}
                    </span>
                  </button>
                )}
              </div>
                </AnimatedDiv>
              ) : null}
            </AnimatePresence>,
            document.body
          )}

        <AddAccountModal open={showAddModal} onClose={() => setShowAddModal(false)} />
      </div>
    </>
  );
}
