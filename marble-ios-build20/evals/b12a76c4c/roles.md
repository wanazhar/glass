| Role | Case | Pass | Tools ran | Rendered in chat | Seconds |
| --- | --- | --- | --- | --- | --- |
| marble | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 20 |
| marble | reverse-split | pass | web_fetch, web_search | yes | 85 |
| marble | ask-finance | pass | glass.marble.ask | yes | 121 |
| marble | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 25 |
| marble | pebbles | pass | subagent | yes | 105 |
| lead | screenshot | pass | glass.screen.capture | yes (Your_desktop_right_now.png) | 20 |
| lead | reverse-split | pass | glass.browser.get_text, glass.browser.navigate, glass.marble.handoff, state, web_fetch, web_search | yes | 401 |
| lead | ask-finance | pass | glass.marble.ask | yes | 60 |
| lead | chart | pass | glass.chart.create | yes (Spending_by_month.glass-chart.json) | 25 |
| lead | pebbles | pass | subagent, web_fetch | yes | 176 |

10 of 10 cases passed.
