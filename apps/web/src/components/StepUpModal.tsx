import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type MouseEvent,
} from "react";
import { X } from "@phosphor-icons/react";

import { describeError } from "../format";
import { t } from "../i18n";
import { useLocale } from "../state";

export interface StepUpModalProps {
  open: boolean;
  title: string;
  description: string;
  confirmLabel: string;
  note?: string;
  onCancel: () => void;
  onConfirm: (code: string) => Promise<void>;
}

export function StepUpModal({
  open,
  title,
  description,
  confirmLabel,
  note,
  onCancel,
  onConfirm,
}: StepUpModalProps) {
  const { locale } = useLocale();
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) {
      return;
    }
    setCode("");
    setError(null);
    setBusy(false);
    const timer = window.setTimeout(() => inputRef.current?.focus(), 0);
    return () => window.clearTimeout(timer);
  }, [open]);

  useEffect(() => {
    if (!open) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) {
        onCancel();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, busy, onCancel]);

  if (!open) {
    return null;
  }

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!/^\d{6}$/.test(code)) {
      setError(t(locale, "stepup.invalid"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onConfirm(code);
    } catch (caught) {
      setError(describeError(locale, caught));
    } finally {
      setBusy(false);
    }
  };

  const handleBackdrop = (event: MouseEvent<HTMLDivElement>) => {
    if (event.target === event.currentTarget && !busy) {
      onCancel();
    }
  };

  return (
    <div className="modal-backdrop" role="presentation" onMouseDown={handleBackdrop}>
      <div
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby="stepup-modal-title"
      >
        <header className="modal-header">
          <h2 id="stepup-modal-title">{title}</h2>
          <button
            type="button"
            className="icon-btn"
            onClick={onCancel}
            disabled={busy}
            aria-label={t(locale, "stepup.close")}
          >
            <X size={18} aria-hidden="true" />
          </button>
        </header>
        <p className="muted modal-description">{description}</p>
        <form className="stack" onSubmit={handleSubmit}>
          <label className="field">
            <span>{t(locale, "stepup.totpLabel")}</span>
            <input
              ref={inputRef}
              className="input totp-input"
              inputMode="numeric"
              autoComplete="one-time-code"
              pattern="\d{6}"
              maxLength={6}
              placeholder={t(locale, "stepup.totpPlaceholder")}
              value={code}
              onChange={(event) =>
                setCode(event.target.value.replace(/\D/g, "").slice(0, 6))
              }
              disabled={busy}
              required
            />
          </label>
          {error && (
            <div className="inline-error" role="alert">
              {error}
            </div>
          )}
          {note && <p className="fine-print">{note}</p>}
          <div className="modal-actions">
            <button
              type="button"
              className="btn btn-secondary"
              onClick={onCancel}
              disabled={busy}
            >
              {t(locale, "common.cancel")}
            </button>
            <button
              type="submit"
              className="btn btn-primary"
              disabled={busy || code.length !== 6}
            >
              {busy ? t(locale, "stepup.cancelling") : confirmLabel}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
