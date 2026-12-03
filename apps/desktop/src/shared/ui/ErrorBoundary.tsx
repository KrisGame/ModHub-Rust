import { Component, createRef } from "react";
import type { ReactNode } from "react";
import { createAppError } from "../ipc/app-error";
import { ErrorState } from "./RequestStatus";

const renderError = createAppError("UI_FAILURE");

export class ErrorBoundary extends Component<
  { children: ReactNode },
  { failed: boolean }
> {
  state = { failed: false };
  private readonly content = createRef<HTMLDivElement>();

  static getDerivedStateFromError() {
    return { failed: true };
  }

  render() {
    return (
      <div ref={this.content} tabIndex={-1}>
        {this.state.failed ? (
          <ErrorState
            error={renderError}
            onRetry={() =>
              this.setState({ failed: false }, () =>
                this.content.current?.focus(),
              )
            }
          />
        ) : (
          this.props.children
        )}
      </div>
    );
  }
}
