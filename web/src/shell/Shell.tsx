import { Route, Switch } from "wouter";
import { NewSession } from "../new-session/NewSession";

export function Shell() {
  return (
    <Switch>
      <Route>
        <NewSession />
      </Route>
    </Switch>
  );
}
