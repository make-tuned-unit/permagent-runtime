import unittest
from worker import support, validate_shape, dependency_order, rename_json_keys, exact_json, unique_object


def reply(value, finish='stop', model='local-code-split'):
    import json
    return {'model':model,'choices':[{'finish_reason':finish,'message':{'content':json.dumps(value)}}]}


class WorkerTests(unittest.TestCase):
    def test_shape_requires_exact_types_and_fields(self):
        self.assertIsNotNone(validate_shape({'count':True},{'count':'integer'}))
        self.assertIsNotNone(validate_shape({'count':1,'extra':2},{'count':'integer'}))
        self.assertIsNotNone(validate_shape({'items':[1]},{'items':'string[]'}))
        self.assertIsNone(validate_shape({'items':[]},{'items':'string[]'}))

    def test_without_checker_is_only_candidate(self):
        r=support('Extract name',{'name':'string'},call=lambda p,t:reply({'name':'Ada'}))
        self.assertEqual(r['status'],'candidate')

    def test_failed_check_repaired_once(self):
        responses=iter([reply({'count':0}),reply({'count':2})])
        r=support('Count',{'count':'integer'},lambda v,t:None if v['count']==2 else 'wrong count',call=lambda p,t:next(responses))
        self.assertEqual(r['status'],'validated');self.assertEqual(len(r['attempts']),2)

    def test_persistent_failure_hands_back_without_candidate(self):
        r=support('Count',{'count':'integer'},lambda v,t:'wrong',call=lambda p,t:reply({'count':0}))
        self.assertEqual(r['status'],'handoff');self.assertEqual(len(r['attempts']),2);self.assertNotIn('result',r)

    def test_truncated_response_is_never_accepted(self):
        r=support('Count',{'count':'integer'},call=lambda p,t:reply({'count':1},'length'))
        self.assertEqual(r['status'],'handoff')

    def test_wrong_model_is_never_accepted(self):
        r=support('Count',{'count':'integer'},call=lambda p,t:reply({'count':1},model='other'))
        self.assertEqual(r['status'],'handoff')

    def test_network_failure_does_not_retry_or_fallback(self):
        def fail(p,t):raise OSError('offline')
        self.assertEqual(support('Count',{'count':'integer'},call=fail)['status'],'handoff')

    def test_oversized_task_rejected_before_transport(self):
        with self.assertRaises(ValueError):support('x'*12001,{'count':'integer'})

    def test_dependency_sort_and_invalid_graphs(self):
        self.assertEqual(dependency_order({'nodes':['C','B','A'], 'edges':['C->A','C->B']}), {'steps':['A','B','C']})
        for graph in [{'nodes':['A','B'],'edges':['A->B','B->A']}, {'nodes':['A'],'edges':['A->Z']}]:
            with self.assertRaises(ValueError): dependency_order(graph)

    def test_rename_preserves_values_and_rejects_collisions(self):
        import json
        source={'old':1, 'rows':[{'old':2,'label':'old'}]}
        self.assertEqual(json.loads(rename_json_keys(source,'old','new')['content']), {'new':1,'rows':[{'new':2,'label':'old'}]})
        self.assertIn('old', source)
        with self.assertRaises(ValueError):rename_json_keys({'old':1,'new':2},'old','new')
        with self.assertRaises(ValueError):rename_json_keys({},'old','new')

    def test_json_values_keep_decimal_precision(self):
        from decimal import Decimal
        import json
        raw='{"old": 10000000000000000.01}'
        value=json.loads(raw,parse_float=Decimal)
        result=rename_json_keys(value,'old','new')['content']
        self.assertEqual(json.loads(result,parse_float=Decimal)['new'],Decimal('10000000000000000.01'))
        with self.assertRaises(ValueError):json.loads('{"x":1,"x":2}',object_pairs_hook=unique_object)

    def test_checker_timeout_hands_back(self):
        import subprocess
        def checker(v,t):raise subprocess.TimeoutExpired('check',t)
        result=support('Count',{'count':'integer'},checker,call=lambda p,t:reply({'count':1}))
        self.assertEqual(result['status'],'handoff')

    def test_graph_error_gets_one_correction(self):
        responses=iter([reply({'nodes':['A'], 'edges':['A has no dependencies']}),reply({'nodes':['A'],'edges':[]})])
        result=support('A has no dependencies',{'steps':'string[]'},kind='planning',call=lambda p,t:next(responses))
        self.assertEqual(result['result'],{'steps':['A']})
        self.assertEqual(len(result['attempts']),2)

    def test_late_checker_cannot_claim_success(self):
        from unittest.mock import patch
        clock=[0.0]
        def check(value, remaining): clock[0]=2.0
        with patch('worker.time.monotonic',side_effect=lambda:clock[0]):
            result=support('Count',{'count':'integer'},check,deadline_seconds=1,call=lambda p,t:reply({'count':1}))
        self.assertEqual(result['status'],'handoff')

    def test_failed_transport_is_counted(self):
        def fail(p,t):raise OSError('offline')
        result=support('Count',{'count':'integer'},call=fail)
        self.assertEqual(len(result['attempts']),1)
        self.assertIn('error',result['attempts'][0])

    def test_cli_candidate_is_not_a_success_exit(self):
        import contextlib
        import io
        import pathlib
        import tempfile
        from unittest.mock import patch
        from worker import main
        with tempfile.TemporaryDirectory() as temp:
            root=pathlib.Path(temp)
            (root/'task').write_text('Count')
            (root/'fields').write_text('{"count":"integer"}')
            args=['worker','--task',str(root/'task'),'--fields',str(root/'fields'),'--output',str(root/'out')]
            result={'status':'candidate','seconds':0,'paid_api_cost_usd':0}
            with patch('sys.argv',args), patch('worker.support',return_value=result), contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(main(),3)


if __name__=='__main__':unittest.main()
