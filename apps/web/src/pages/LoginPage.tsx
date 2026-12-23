import { useState, type FormEvent } from "react";
import { LockKey, ShieldCheck } from "@phosphor-icons/react";

import { ApiError, fetchSession, login } from "../api/client";
import { describeError } from "../format";
import { errorMessage, t } from "../i18n";
import { ROUTES, useRouter } from "../router";
import { useAuth, useLocale } from "../state";

export function LoginPage() {
  const { locale } = useLocale();
  const { signIn } = useAuth();
  const { navigate } = useRouter();
  const [password, setPassword] = useState("");
  const [totpCode, setTotpCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (password.length === 0 || totpCode.length === 0) {
      setError(t(locale, "login.invalidInput"));
      return;
    }
    if (!/^\d{6}$/.test(totpCode)) {
      setError(t(locale, "login.totpFormat"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await login(password, totpCode);
      const session = await fetchSession();
      setPassword("");
      setTotpCode("");
      signIn(session);
      navigate(ROUTES.etf11, { replace: true });
    } catch (caught) {
      if (caught instanceof ApiError) {
        setError(errorMessage(locale, caught.code, caught.message));
      } else {
        setError(describeError(locale, caught));
      }
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-screen">
      <div className="login-card">
        <div className="login-brand">
          <span className="login-mark" aria-hidden="true">
            <LockKey size={22} weight="duotone" />
          </span>
          <div>
            <div className="eyebrow">{t(locale, "login.ownerOnly")}</div>
            <h1>{t(locale, "app.name")}</h1>
          </div>
        </div>
        <h2 className="login-title">{t(locale, "login.title")}</h2>
        <p className="muted">{t(locale, "login.subtitle")}</p>

        <form className="stack" onSubmit={handleSubmit} noValidate>
          <label className="field">
            <span>{t(locale, "login.password")}</span>
            <input
              className="input"
              type="password"
              autoComplete="current-password"
              placeholder={t(locale, "login.passwordPlaceholder")}
              value={password}
              onChange={(event) => setPassword(event.target.value)}
              disabled={busy}
              required
            />
          </label>
          <label className="field">
            <span>{t(locale, "login.totp")}</span>
            <input
              className="input totp-input"
              inputMode="numeric"
              autoComplete="one-time-code"
              pattern="\d{6}"
              maxLength={6}
              placeholder={t(locale, "login.totpPlaceholder")}
              value={totpCode}
              onChange={(event) =>
                setTotpCode(event.target.value.replace(/\D/g, "").slice(0, 6))
              }
              disabled={busy}
              required
            />
            <small className="field-hint">{t(locale, "login.totpHint")}</small>
          </label>

          {error && (
            <div className="inline-error" role="alert">
              {error}
            </div>
          )}

          <button type="submit" className="btn btn-primary btn-block" disabled={busy}>
            <ShieldCheck size={17} aria-hidden="true" />
            {busy ? t(locale, "login.submitting") : t(locale, "login.submit")}
          </button>
        </form>

        <p className="fine-print login-note">{t(locale, "login.securityNote")}</p>
      </div>
    </div>
  );
}
